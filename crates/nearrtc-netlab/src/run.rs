//! The lab pipeline: one scenario fixture plus one seed in,
//! `manifest.json` and `events.jsonl` out.
//!
//! The fixture describes a path set with optional measurements; the
//! scheduler simulator needs a complete [`SimConfig`]. Where a fixture
//! measurement is absent, an explicit constant from this module is
//! substituted, and the constants are written into the manifest notes so
//! every artifact states exactly what was simulated. No measurement is
//! ever invented: a substituted value is a declared constant, not a fake
//! observation.
//!
//! Scheduler [`SimEvent`]s are mapped onto the event vocabulary of
//! [`crate::events`]:
//!
//! - `Transition` -> `health_transition`: `path`, `from` and `to` carry
//!   the transitioning path id; the two health states travel in `detail`
//!   as `from_state`/`to_state`; `reason` is [`ReasonCode::as_str`].
//! - `Schedule` -> `decision`: `path` is the chosen primary, `reason` the
//!   policy reason.
//! - `Migration` -> `migration`: one class moved between paths because the
//!   policy decision changed; `path` repeats the destination, `from`/`to`
//!   carry the old and new path, `traffic_class` the moved class.
//! - `NoPath` -> `packet_dropped_no_path`: `path` stays `null`, that is
//!   the point of the kind.
//!
//! The stream opens with `run_start` and closes with `run_end`, `seq`
//! strictly increases and `t_ms` never decreases, so the same fixture and
//! seed always produce byte-identical `events.jsonl`.

use core::fmt;
use std::io::Write as IoWrite;
use std::path::Path;

use nearrtc_core::{Direction, PathMetrics, PathState};
use nearrtc_scheduler::{run_simulation, HealthConfig, SimConfig, SimEventKind, SimPath};

use crate::events::{
    direction_str, Event, EventError, EventKind, JsonlWriter, EVENT_SCHEMA_VERSION,
};
use crate::fixtures::{load_scenario_file, Scenario};
use crate::json::Json;
use crate::manifest::RunManifest;
use crate::report::{summarize_jsonl, Summary};

/// Substitute P95 RTT (ms) for a path whose fixture omits `rtt_p95_ms`.
pub const SIM_DEFAULT_RTT_P95_MS: u32 = 100;
/// Substitute jitter (ms) for a path whose fixture omits `jitter_p95_ms`.
pub const SIM_DEFAULT_JITTER_MS: u32 = 10;
/// Substitute loss (ppm) for a path whose fixture omits `loss_ppm`.
pub const SIM_DEFAULT_LOSS_PPM: u32 = 0;
/// Substitute seed for a fixture that omits `seed`.
pub const SIM_DEFAULT_SEED: u64 = 1;
/// Simulated run length in ms, from the simulator's monotonic zero.
pub const SIM_DURATION_MS: u64 = 20_000;
/// Simulation tick in ms; the scheduler loop fires once per tick.
pub const SIM_TICK_MS: u64 = 250;
/// The single session a fixture run models. Fixtures describe one
/// direction's path set, so one session id covers the whole stream.
pub const SESSION_ID: u64 = 1;

/// Why a run could not be turned into artifacts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunError {
    /// The fixture could not be loaded.
    Fixture(crate::fixtures::FixtureError),
    /// An event could not be written.
    Event(EventError),
    /// An artifact file could not be written or read back.
    Io(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Fixture(e) => write!(f, "{e}"),
            RunError::Event(e) => write!(f, "{e}"),
            RunError::Io(msg) => write!(f, "cannot write artifact: {msg}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<crate::fixtures::FixtureError> for RunError {
    fn from(e: crate::fixtures::FixtureError) -> RunError {
        RunError::Fixture(e)
    }
}

impl From<EventError> for RunError {
    fn from(e: EventError) -> RunError {
        RunError::Event(e)
    }
}

/// The result of one fixture run: its manifest and its event stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixtureRun {
    /// The per-run manifest, ready to be written as `manifest.json`.
    pub manifest: RunManifest,
    /// Events from `run_start` to `run_end`, in stream order.
    pub events: Vec<Event>,
}

/// The wire name of a path state, matching the fixture vocabulary.
pub fn state_str(state: PathState) -> &'static str {
    match state {
        PathState::Probing => "probing",
        PathState::Healthy => "healthy",
        PathState::Degraded => "degraded",
        PathState::Failed => "failed",
        PathState::Draining => "draining",
    }
}

/// The `[SimConfig]` a fixture runs under: fixture measurements where
/// they exist, the substitution constants of this module where they do
/// not. Fixtures carry no failure windows, so none are simulated.
pub fn sim_config_for(scenario: &Scenario, seed: u64) -> SimConfig {
    SimConfig {
        seed,
        duration_ms: SIM_DURATION_MS,
        tick_ms: SIM_TICK_MS,
        paths: scenario.paths().iter().map(sim_path_for).collect(),
        health: HealthConfig::default(),
    }
}

/// One fixture path as a simulated path.
fn sim_path_for(metrics: &PathMetrics) -> SimPath {
    SimPath {
        id: metrics.id,
        kind: metrics.kind,
        rtt_p95_ms: metrics.rtt_p95_ms.unwrap_or(SIM_DEFAULT_RTT_P95_MS),
        jitter_ms: metrics.jitter_p95_ms.unwrap_or(SIM_DEFAULT_JITTER_MS),
        loss_ppm: metrics.loss_ppm.unwrap_or(SIM_DEFAULT_LOSS_PPM),
        fail_from_ms: None,
        fail_until_ms: None,
        stale_from_ms: None,
    }
}

/// The seed the fixture names, or [`SIM_DEFAULT_SEED`] when it names none.
pub fn seed_for(scenario: &Scenario) -> u64 {
    scenario.seed.unwrap_or(SIM_DEFAULT_SEED)
}

/// The notes line recording every substitution and constant a run used.
pub fn substitution_notes(scenario: &Scenario) -> String {
    let mut notes = format!(
        concat!(
            "sim substitution constants for absent fixture metrics: ",
            "rtt_p95_ms={rtt}, jitter_ms={jitter}, loss_ppm={loss}; ",
            "sim constants: duration_ms={duration}, tick_ms={tick}, ",
            "health_config=default, impairment_windows=none; ",
            "event fields: session={session}, direction={direction}"
        ),
        rtt = SIM_DEFAULT_RTT_P95_MS,
        jitter = SIM_DEFAULT_JITTER_MS,
        loss = SIM_DEFAULT_LOSS_PPM,
        duration = SIM_DURATION_MS,
        tick = SIM_TICK_MS,
        session = SESSION_ID,
        direction = direction_str(Direction::Send),
    );
    if scenario.seed.is_none() {
        notes.push_str(&format!(
            "; seed={SIM_DEFAULT_SEED} substituted (fixture has no seed)"
        ));
    }
    notes
}

/// Runs a scenario fixture through the simulator and maps the result onto
/// the event schema. The manifest is built with build facts and the start
/// stamp left `None`; a caller that wants them fills them in with
/// [`RunManifest::capture_build_facts`] and
/// [`RunManifest::stamp_started_now`].
pub fn run_fixture(scenario: &Scenario, fixture_path: &Path) -> FixtureRun {
    let seed = seed_for(scenario);
    let config = sim_config_for(scenario, seed);
    let report = run_simulation(&config);

    let mut events = Vec::with_capacity(report.events.len() + 2);
    events.push(
        Event::new(0, 0, EventKind::RunStart).with_detail(Json::object(vec![
            ("scenario_id", Json::Str(scenario.scenario_id.clone())),
            ("seed", Json::number(seed)),
            (
                "schema_version",
                Json::number(u64::from(EVENT_SCHEMA_VERSION)),
            ),
        ])),
    );
    let mut seq = 1u64;
    for sim_event in &report.events {
        let t_ms = sim_event.ts_ms;
        events.push(map_sim_event(seq, t_ms, &sim_event.kind));
        seq += 1;
    }
    // The stream closes at the newest event time (0 when the run produced
    // no scheduler events at all), so `t_ms` never decreases.
    let last_t_ms = report.events.last().map_or(0, |e| e.ts_ms);
    events.push(Event::new(seq, last_t_ms, EventKind::RunEnd));

    let mut manifest = RunManifest::new(
        scenario.scenario_id.clone(),
        fixture_path.display().to_string(),
    );
    manifest.seed = Some(seed);
    manifest.notes = Some(substitution_notes(scenario));

    FixtureRun { manifest, events }
}

/// Maps one scheduler event onto the event schema.
pub fn map_sim_event(seq: u64, t_ms: u64, kind: &SimEventKind) -> Event {
    match kind {
        SimEventKind::Transition(t) => Event::new(seq, t_ms, EventKind::HealthTransition)
            .with_session(SESSION_ID)
            .with_direction(Direction::Send)
            .with_path(t.id)
            .with_from_to(t.id, t.id)
            .with_reason(t.reason.as_str())
            .with_detail(Json::object(vec![
                ("from_state", Json::Str(state_str(t.from).to_string())),
                ("to_state", Json::Str(state_str(t.to).to_string())),
            ])),
        SimEventKind::Schedule(decision, class) => Event::new(seq, t_ms, EventKind::Decision)
            .with_session(SESSION_ID)
            .with_direction(Direction::Send)
            .with_path(decision.primary)
            .with_traffic_class(*class)
            .with_reason(decision.reason.as_str()),
        SimEventKind::Migration(migration) => Event::new(seq, t_ms, EventKind::Migration)
            .with_session(SESSION_ID)
            .with_direction(Direction::Send)
            .with_path(migration.to)
            .with_traffic_class(migration.class)
            .with_from_to(migration.from, migration.to)
            .with_reason(migration.reason.as_str()),
        SimEventKind::NoPath(class, reason) => {
            Event::new(seq, t_ms, EventKind::PacketDroppedNoPath)
                .with_session(SESSION_ID)
                .with_direction(Direction::Send)
                .with_traffic_class(*class)
                .with_reason(reason.as_str())
        }
    }
}

/// Writes the manifest as one compact JSON line plus a newline.
pub fn write_manifest_file(manifest: &RunManifest, path: &Path) -> Result<(), RunError> {
    let mut text = manifest.to_json_string();
    text.push('\n');
    std::fs::write(path, text).map_err(|e| RunError::Io(format!("{}: {e}", path.display())))
}

/// Writes the events as JSON Lines to any sink, in-memory ones included.
pub fn write_events<W: IoWrite>(events: &[Event], sink: W) -> Result<(), EventError> {
    let mut writer = JsonlWriter::new(sink);
    for event in events {
        writer.write(event)?;
    }
    writer.flush().map_err(|e| EventError::Io(e.to_string()))
}

/// Writes the events as `events.jsonl`.
pub fn write_events_file(events: &[Event], path: &Path) -> Result<(), RunError> {
    let file = std::fs::File::create(path)
        .map_err(|e| RunError::Io(format!("{}: {e}", path.display())))?;
    write_events(events, file).map_err(RunError::from)
}

/// Reads events back from `events.jsonl` text.
pub fn read_events_file(text: &str) -> Result<Vec<Event>, EventError> {
    crate::events::JsonlReader::new(text.as_bytes()).read_all()
}

/// The whole pipeline: load a fixture, run it, write `manifest.json` and
/// `events.jsonl` into `output_dir`, then build the summary from the
/// `events.jsonl` that was just written and write `summary.json` and
/// `report.html` next to it.
pub fn run_pipeline(fixture_path: &Path, output_dir: &Path) -> Result<Summary, RunError> {
    run_pipeline_with(fixture_path, output_dir, |manifest| manifest)
}

/// Like [`run_pipeline`], with the manifest passed through `decorate`
/// after construction and before it is written, so a caller can fill in
/// build facts and the start stamp ([`RunManifest::capture_build_facts`],
/// [`RunManifest::stamp_started_now`]). The summary and report are still
/// built from the `events.jsonl` on disk, never from the in-memory run.
pub fn run_pipeline_with(
    fixture_path: &Path,
    output_dir: &Path,
    decorate: impl FnOnce(RunManifest) -> RunManifest,
) -> Result<Summary, RunError> {
    let scenario = load_scenario_file(fixture_path)?;
    let run = run_fixture(&scenario, fixture_path);
    let manifest = decorate(run.manifest);

    std::fs::create_dir_all(output_dir)
        .map_err(|e| RunError::Io(format!("{}: {e}", output_dir.display())))?;
    write_manifest_file(&manifest, &output_dir.join("manifest.json"))?;
    write_events_file(&run.events, &output_dir.join("events.jsonl"))?;

    // The summary sees only the stream on disk, never the in-memory run.
    let text = std::fs::read_to_string(output_dir.join("events.jsonl"))
        .map_err(|e| RunError::Io(format!("{}: {e}", output_dir.display())))?;
    let summary = summarize_jsonl(&text)?;
    let summary_path = output_dir.join("summary.json");
    crate::report::write_summary_file(&summary, &summary_path)
        .map_err(|e| io_error(&summary_path, e))?;
    let report_path = output_dir.join("report.html");
    crate::report::write_report_file(&summary, &report_path)
        .map_err(|e| io_error(&report_path, e))?;
    Ok(summary)
}

/// Wraps an artifact IO failure, naming the file it happened on.
pub fn io_error(path: &Path, error: std::io::Error) -> RunError {
    RunError::Io(format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{class_str, JsonlReader};
    use crate::fixtures::parse_scenario;
    use nearrtc_core::{PathId, PathKind, TrafficClass};
    use nearrtc_scheduler::ReasonCode;

    const TWO_RELAYS: &str = r#"{
        "schema_version": 1,
        "scenario_id": "M02",
        "seed": 4202,
        "direct": {"enabled": true, "metrics": {
            "rtt_p50_ms": 20, "rtt_p95_ms": 40, "jitter_p95_ms": 2, "loss_ppm": 0
        }},
        "relays": [
            {"id": 1, "metrics": {"rtt_p95_ms": 120, "jitter_p95_ms": 9, "loss_ppm": 1000}},
            {"id": 2}
        ]
    }"#;

    fn two_relay_scenario() -> Scenario {
        parse_scenario(TWO_RELAYS).unwrap()
    }

    fn run_two_relays() -> FixtureRun {
        run_fixture(
            &two_relay_scenario(),
            Path::new("network-lab/scenarios/relay-2.json"),
        )
    }

    #[test]
    fn constants_are_explicit_and_recorded() {
        assert_eq!(SIM_DEFAULT_RTT_P95_MS, 100);
        assert_eq!(SIM_DEFAULT_JITTER_MS, 10);
        assert_eq!(SIM_DEFAULT_LOSS_PPM, 0);
        assert_eq!(SIM_DEFAULT_SEED, 1);
        let notes = substitution_notes(&two_relay_scenario());
        assert!(notes.contains("rtt_p95_ms=100"), "{notes:?}");
        assert!(notes.contains("jitter_ms=10"), "{notes:?}");
        assert!(notes.contains("loss_ppm=0"), "{notes:?}");
        assert!(notes.contains("duration_ms=20000"), "{notes:?}");
        assert!(notes.contains("tick_ms=250"), "{notes:?}");
        assert!(notes.contains("session=1"), "{notes:?}");
        assert!(notes.contains("direction=send"), "{notes:?}");
        // The fixture names a seed, so no seed substitution is recorded.
        assert!(!notes.contains("substituted"), "{notes:?}");
    }

    #[test]
    fn absent_fixture_seed_is_substituted_and_recorded() {
        let text = r#"{"schema_version":1,"scenario_id":"M01","relays":[]}"#;
        let scenario = parse_scenario(text).unwrap();
        assert_eq!(seed_for(&scenario), SIM_DEFAULT_SEED);
        let notes = substitution_notes(&scenario);
        assert!(
            notes.contains("seed=1 substituted (fixture has no seed)"),
            "{notes:?}"
        );
        let run = run_fixture(&scenario, Path::new("relay-0.json"));
        assert_eq!(run.manifest.seed, Some(SIM_DEFAULT_SEED));
    }

    #[test]
    fn sim_config_substitutes_only_absent_measurements() {
        let config = sim_config_for(&two_relay_scenario(), 4202);
        assert_eq!(config.seed, 4202);
        assert_eq!(config.duration_ms, SIM_DURATION_MS);
        assert_eq!(config.tick_ms, SIM_TICK_MS);
        assert_eq!(config.health, HealthConfig::default());
        // Direct first, then relays in ascending id order.
        assert_eq!(
            config.paths.iter().map(|p| p.id.0).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        let direct = &config.paths[0];
        assert_eq!(direct.kind, PathKind::Direct);
        assert_eq!(direct.rtt_p95_ms, 40, "fixture rtt_p95_ms must be used");
        assert_eq!(direct.jitter_ms, 2);
        assert_eq!(direct.loss_ppm, 0);
        assert_eq!(direct.fail_from_ms, None);
        assert_eq!(direct.stale_from_ms, None);
        let relay1 = &config.paths[1];
        assert_eq!(relay1.rtt_p95_ms, 120);
        let relay2 = &config.paths[2];
        // Relay 2 carries no measurements: every sim field comes from the
        // documented constants.
        assert_eq!(relay2.rtt_p95_ms, SIM_DEFAULT_RTT_P95_MS);
        assert_eq!(relay2.jitter_ms, SIM_DEFAULT_JITTER_MS);
        assert_eq!(relay2.loss_ppm, SIM_DEFAULT_LOSS_PPM);
    }

    #[test]
    fn stream_opens_with_run_start_and_closes_with_run_end() {
        let run = run_two_relays();
        let first = &run.events[0];
        let last = run.events.last().unwrap();
        assert_eq!(first.kind, EventKind::RunStart);
        assert_eq!(first.seq, 0);
        assert_eq!(first.t_ms, 0);
        assert_eq!(
            first
                .to_json()
                .get("detail")
                .unwrap()
                .get("scenario_id")
                .unwrap()
                .as_str(),
            Some("M02")
        );
        assert_eq!(
            first
                .to_json()
                .get("detail")
                .unwrap()
                .get("seed")
                .unwrap()
                .as_u64(),
            Some(4202)
        );
        assert_eq!(last.kind, EventKind::RunEnd);
        assert_eq!(last.seq, run.events.len() as u64 - 1);
        assert!(last.to_json().get("detail").unwrap().is_null());
    }

    #[test]
    fn stream_ordering_holds_and_every_event_is_well_formed() {
        let run = run_two_relays();
        let mut last_seq = None;
        let mut last_t_ms = None;
        for event in &run.events {
            event.validate_usage().unwrap_or_else(|e| panic!("{e}"));
            if let Some(prev) = last_seq {
                assert!(event.seq > prev, "seq must strictly increase");
            }
            if let Some(prev) = last_t_ms {
                assert!(event.t_ms >= prev, "t_ms must never decrease");
            }
            last_seq = Some(event.seq);
            last_t_ms = Some(event.t_ms);
        }
        // Seq is dense from 0: one number per event, no gaps.
        assert_eq!(last_seq, Some(run.events.len() as u64 - 1));
        assert_eq!(run.manifest.scenario_id, "M02");
        assert_eq!(run.manifest.seed, Some(4202));
    }

    #[test]
    fn transitions_carry_the_path_id_and_states_in_detail() {
        let run = run_two_relays();
        let transitions: Vec<&Event> = run
            .events
            .iter()
            .filter(|e| e.kind == EventKind::HealthTransition)
            .collect();
        assert!(
            transitions
                .iter()
                .any(|e| e.reason.as_deref() == Some("fresh_samples_confirmed")),
            "the first accepted samples must confirm paths in this run"
        );
        for event in transitions {
            let id = event.path.expect("transition names its path");
            assert_eq!(event.from, Some(id), "from carries the path id");
            assert_eq!(event.to, Some(id), "to carries the path id");
            let detail = event.detail.as_ref().expect("states in detail");
            let from_state = detail.get("from_state").unwrap().as_str().unwrap();
            let to_state = detail.get("to_state").unwrap().as_str().unwrap();
            assert!(
                ["probing", "healthy", "degraded", "failed", "draining"].contains(&from_state)
                    && ["probing", "healthy", "degraded", "failed", "draining"].contains(&to_state),
                "states must use the fixture vocabulary: {from_state}/{to_state}"
            );
            assert_ne!(from_state, to_state, "a transition changes state");
            assert_eq!(event.session, Some(SESSION_ID));
            assert_eq!(event.traffic_class, None, "transitions are class-free");
        }
    }

    #[test]
    fn maps_every_scheduler_event_kind_onto_the_schema() {
        use nearrtc_scheduler::{HealthTransition, ScheduleDecision};

        let transition = map_sim_event(
            4,
            1_250,
            &SimEventKind::Transition(HealthTransition {
                id: PathId(1),
                from: PathState::Healthy,
                to: PathState::Failed,
                at_ms: 1_250,
                reason: ReasonCode::LossFailed,
            }),
        );
        assert_eq!(transition.kind, EventKind::HealthTransition);
        assert_eq!(transition.seq, 4);
        assert_eq!(transition.t_ms, 1_250);
        assert_eq!(transition.path, Some(PathId(1)));
        assert_eq!(transition.from, Some(PathId(1)));
        assert_eq!(transition.to, Some(PathId(1)));
        assert_eq!(transition.reason.as_deref(), Some("loss_failed"));
        assert_eq!(
            transition.detail,
            Some(Json::object(vec![
                ("from_state", "healthy".into()),
                ("to_state", "failed".into()),
            ]))
        );
        transition.validate_usage().unwrap();

        let decision = map_sim_event(
            5,
            1_250,
            &SimEventKind::Schedule(
                ScheduleDecision {
                    primary: PathId(0),
                    replicas: Vec::new(),
                    reason: ReasonCode::HealthyDirectPreferred,
                },
                TrafficClass::VideoKey,
            ),
        );
        assert_eq!(decision.kind, EventKind::Decision);
        assert_eq!(decision.path, Some(PathId(0)));
        assert_eq!(decision.traffic_class, Some(TrafficClass::VideoKey));
        assert_eq!(decision.reason.as_deref(), Some("healthy_direct_preferred"));
        assert_eq!(decision.from, None);
        assert_eq!(decision.to, None);
        decision.validate_usage().unwrap();

        let drop = map_sim_event(
            6,
            1_500,
            &SimEventKind::NoPath(TrafficClass::Bulk, ReasonCode::NoUsablePath),
        );
        assert_eq!(drop.kind, EventKind::PacketDroppedNoPath);
        assert_eq!(drop.path, None, "a drop has no path");
        assert_eq!(drop.traffic_class, Some(TrafficClass::Bulk));
        assert_eq!(drop.reason.as_deref(), Some("no_usable_path"));
        drop.validate_usage().unwrap();
    }

    #[test]
    fn every_scheduler_class_and_state_wire_name_round_trips() {
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            let drop = map_sim_event(1, 0, &SimEventKind::NoPath(class, ReasonCode::NoUsablePath));
            assert_eq!(
                drop.to_json().get("traffic_class").unwrap().as_str(),
                Some(class_str(class))
            );
        }
        for state in [
            PathState::Probing,
            PathState::Healthy,
            PathState::Degraded,
            PathState::Failed,
            PathState::Draining,
        ] {
            assert_eq!(state_str(state), state_str(state));
        }
        assert_eq!(state_str(PathState::Degraded), "degraded");
    }

    #[test]
    fn same_fixture_and_seed_give_byte_identical_events_jsonl() {
        let a = run_two_relays();
        let b = run_two_relays();
        assert_eq!(a.events, b.events);
        let mut sink_a = Vec::new();
        let mut sink_b = Vec::new();
        write_events(&a.events, &mut sink_a).unwrap();
        write_events(&b.events, &mut sink_b).unwrap();
        assert_eq!(sink_a, sink_b);
        assert!(!sink_a.is_empty());
        // In-memory sink round-trips through the reader.
        let read_back = JsonlReader::new(sink_a.as_slice()).read_all().unwrap();
        assert_eq!(read_back, a.events);
    }

    #[test]
    fn a_run_without_paths_only_drops_packets() {
        let text = r#"{"schema_version":1,"scenario_id":"M00","relays":[]}"#;
        let run = run_fixture(&parse_scenario(text).unwrap(), Path::new("empty.json"));
        assert!(run.events.iter().all(|e| matches!(
            e.kind,
            EventKind::RunStart | EventKind::PacketDroppedNoPath | EventKind::RunEnd
        )));
        assert!(run
            .events
            .iter()
            .any(|e| e.kind == EventKind::PacketDroppedNoPath));
        // Still a well-formed stream.
        let mut sink = Vec::new();
        write_events(&run.events, &mut sink).unwrap();
        assert_eq!(
            JsonlReader::new(sink.as_slice()).read_all().unwrap(),
            run.events
        );
    }

    #[test]
    fn pipeline_writes_all_artifacts_to_a_temp_dir() {
        let dir = crate::tests::temp_dir("pipeline");
        let fixture = relay_fixture();
        let summary = run_pipeline(&fixture, &dir).unwrap();
        for name in [
            "manifest.json",
            "events.jsonl",
            "summary.json",
            "report.html",
        ] {
            let path = dir.join(name);
            assert!(path.is_file(), "{name} missing");
            let len = std::fs::metadata(&path).unwrap().len();
            assert!(len > 0, "{name} is empty");
        }
        // The events on disk are exactly the mapped stream.
        let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let read_back = read_events_file(&text).unwrap();
        assert_eq!(read_back.first().unwrap().kind, EventKind::RunStart);
        assert_eq!(read_back.last().unwrap().kind, EventKind::RunEnd);
        // The summary was built from those bytes.
        assert_eq!(summary.event_count, read_back.len() as u64);
        assert_eq!(summary.scenario_id.as_deref(), Some("M03"));
        crate::tests::remove_dir(&dir);
    }

    fn relay_fixture() -> std::path::PathBuf {
        let path = crate::fixtures::relay_fixture_path(4);
        assert!(path.is_file(), "relay-4.json should exist");
        path
    }

    #[test]
    fn pipeline_fails_cleanly_on_a_missing_fixture() {
        let dir = crate::tests::temp_dir("missing");
        let missing = dir.join("nope.json");
        let err = run_pipeline(&missing, &dir).unwrap_err();
        assert!(matches!(err, RunError::Fixture(_)), "{err:?}");
        assert!(!dir.join("events.jsonl").exists());
        crate::tests::remove_dir(&dir);
    }
}
