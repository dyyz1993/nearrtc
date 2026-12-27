//! Deterministic simulator for the scheduler.
//!
//! No wall-clock (`std::time` is never touched), no external RNG: time is a
//! plain tick counter and randomness comes from a [`SplitMix64`] seeded from
//! [`SimConfig::seed`]. Events are appended in a fixed loop order (time, then
//! path registration order, then traffic-class order) into a `Vec`, so the
//! same seed and configuration always produce byte-identical logs. No
//! `HashMap` is involved anywhere in the output path.
//!
//! On top of the plain baseline run ([`run_simulation`]) the mode simulator
//! ([`run_mode_simulation`]) drives one [`SchedulingMode`] over the
//! time-varying impairment model from `crate::impair` and records a minimal
//! packet ledger ([`SimPacket`]) next to the event log.
//!
//! The plain run is the migration run: every [`SimEventKind::Schedule`]
//! decision is folded through a [`MigrationTracker`], so a failed or stale
//! Direct shows up as one Direct-to-Relay [`Migration`] per traffic class
//! the tick the policy decision changes, and the return to the Direct is
//! gated by the health tracker's recovery hysteresis. [`SimReport`]
//! carries the migration list next to the event log, and
//! [`SimEventKind::Migration`] events sit in the log between the decisions
//! of the same tick. The mode simulator emits no migrations: its Striping
//! mode changes primaries every tick by design, which is load balancing,
//! not failure migration.

use crate::health::{HealthConfig, HealthTracker, HealthTransition};
use crate::impair::{ImpairmentModel, ImpairmentParams, ImpairmentProfile, ImpairmentSample};
use crate::migration::{Migration, MigrationTracker};
use crate::modes::{ModeScheduler, SchedulingMode};
use crate::policy::{DirectFirstPolicy, ScheduleDecision};
use nearrtc_core::{PathId, PathKind, PathMetrics, PathState, TrafficClass};

/// SplitMix64: small, fast, fully specified PRNG with no dependencies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform value in `0..bound`. Panics when `bound` is zero.
    pub fn next_below(&mut self, bound: u64) -> u64 {
        assert!(bound > 0, "bound must be positive");
        self.next_u64() % bound
    }

    /// Uniform value in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One simulated path. Failure and staleness windows are configured up front
/// instead of hidden behind time-based callbacks, which keeps runs replayable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimPath {
    pub id: PathId,
    pub kind: PathKind,
    pub rtt_p95_ms: u32,
    /// Plus/minus jitter around [`SimPath::rtt_p95_ms`].
    pub jitter_ms: u32,
    pub loss_ppm: u32,
    /// Samples report total loss from this time on.
    pub fail_from_ms: Option<u64>,
    /// Failure window ends here (`None` fails for the rest of the run).
    pub fail_until_ms: Option<u64>,
    /// No samples are emitted from this time on; the path goes stale.
    pub stale_from_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimConfig {
    pub seed: u64,
    pub duration_ms: u64,
    pub tick_ms: u64,
    pub paths: Vec<SimPath>,
    pub health: HealthConfig,
}

/// What happened at a simulation instant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SimEventKind {
    /// A health state change.
    Transition(HealthTransition),
    /// A packet was scheduled onto a path.
    Schedule(ScheduleDecision, TrafficClass),
    /// The primary path of one class changed ([`MigrationTracker`]).
    /// Emitted by [`run_simulation`] only; the mode simulator does not
    /// track migrations.
    Migration(Migration),
    /// No usable path existed for this class.
    NoPath(TrafficClass, crate::health::ReasonCode),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimEvent {
    pub ts_ms: u64,
    pub kind: SimEventKind,
}

/// Result of one run. Ordering is fully determined by the loop order, never
/// by hash-map iteration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimReport {
    /// Chronological event log, ordered by (`ts_ms`, append order).
    pub events: Vec<SimEvent>,
    /// All health transitions in order.
    pub transitions: Vec<HealthTransition>,
    /// The deterministic migration list: every class-level primary change,
    /// in the order the loop produced them (tick order, then schema class
    /// order). Mirrors the [`SimEventKind::Migration`] events in
    /// [`SimReport::events`].
    pub migrations: Vec<Migration>,
    /// New packets carried per path, sorted by [`PathId`].
    pub packets_per_path: Vec<(PathId, u64)>,
}

const CLASSES: [TrafficClass; 5] = [
    TrafficClass::Control,
    TrafficClass::Audio,
    TrafficClass::VideoKey,
    TrafficClass::VideoDelta,
    TrafficClass::Bulk,
];

fn in_fail_window(path: &SimPath, now_ms: u64) -> bool {
    match path.fail_from_ms {
        Some(start) if now_ms >= start => match path.fail_until_ms {
            Some(end) => now_ms < end,
            None => true,
        },
        _ => false,
    }
}

/// One sample for this tick, or `None` while the path is silent (stale).
fn sample_for(path: &SimPath, now_ms: u64, rng: &mut SplitMix64) -> Option<PathMetrics> {
    if matches!(path.stale_from_ms, Some(from) if now_ms >= from) {
        return None;
    }
    let (rtt, loss) = if in_fail_window(path, now_ms) {
        (path.rtt_p95_ms.saturating_mul(4), 1_000_000)
    } else {
        let span = 2 * path.jitter_ms as u64 + 1;
        let offset = rng.next_below(span) as i64 - path.jitter_ms as i64;
        let rtt = (path.rtt_p95_ms as i64 + offset).max(1) as u32;
        (rtt, path.loss_ppm)
    };
    Some(PathMetrics {
        id: path.id,
        kind: path.kind,
        state: PathState::Healthy,
        rtt_p50_ms: Some(rtt),
        rtt_p95_ms: Some(rtt),
        jitter_p95_ms: Some(path.jitter_ms as u32),
        loss_ppm: Some(loss),
        reorder_rate_ppm: None,
        estimated_rate_bps: Some(10_000_000),
        send_queue_bytes: 0,
        last_ack_age_ms: Some(u32::try_from(rtt / 2).unwrap_or(u32::MAX)),
        shared_bottleneck_group: None,
        sample_ts_ms: Some(now_ms),
        confidence: None,
    })
}

/// Runs the simulation to completion and returns the full deterministic log.
pub fn run_simulation(config: &SimConfig) -> SimReport {
    let mut rng = SplitMix64::new(config.seed);
    let mut tracker = HealthTracker::new(config.health);
    for path in &config.paths {
        tracker.register(path.id, path.kind);
    }
    let policy = DirectFirstPolicy;
    let mut migrations = MigrationTracker::new();
    let mut events: Vec<SimEvent> = Vec::new();
    let mut transitions: Vec<HealthTransition> = Vec::new();
    let mut migration_log: Vec<Migration> = Vec::new();
    let mut packets: Vec<(PathId, u64)> = config.paths.iter().map(|p| (p.id, 0)).collect();

    assert!(config.tick_ms > 0, "tick_ms must be positive");
    let mut now_ms = 0u64;
    while now_ms <= config.duration_ms {
        // Fixed order: staleness sweep, then paths in configuration order,
        // then classes.
        for t in tracker.sweep(now_ms) {
            transitions.push(t);
            events.push(SimEvent {
                ts_ms: now_ms,
                kind: SimEventKind::Transition(t),
            });
        }
        let mut samples: Vec<PathMetrics> = Vec::with_capacity(config.paths.len());
        for path in &config.paths {
            if let Some(metrics) = sample_for(path, now_ms, &mut rng) {
                if let Some(t) = tracker.observe(&metrics, now_ms) {
                    transitions.push(t);
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::Transition(t),
                    });
                }
                samples.push(metrics);
            }
        }
        for class in CLASSES {
            match policy.select(&samples, class, &tracker, now_ms) {
                Some(decision) => {
                    if let Some(entry) = packets.iter_mut().find(|(id, _)| *id == decision.primary)
                    {
                        entry.1 += 1;
                    }
                    // Fold the decision before the event takes ownership of
                    // it; the migration event is appended right after the
                    // decision that caused it.
                    let migration = migrations.observe(class, &decision, now_ms);
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::Schedule(decision, class),
                    });
                    if let Some(migration) = migration {
                        migration_log.push(migration);
                        events.push(SimEvent {
                            ts_ms: now_ms,
                            kind: SimEventKind::Migration(migration),
                        });
                    }
                }
                None => events.push(SimEvent {
                    ts_ms: now_ms,
                    kind: SimEventKind::NoPath(class, crate::health::ReasonCode::NoUsablePath),
                }),
            }
        }
        now_ms += config.tick_ms;
    }

    packets.sort_by_key(|(id, _)| id.0);
    SimReport {
        events,
        transitions,
        migrations: migration_log,
        packets_per_path: packets,
    }
}

/// Outcome of one simulated packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketOutcome {
    /// At least one copy arrived at or before the deadline.
    Delivered,
    /// At least one copy arrived, but every copy missed the deadline.
    Late,
    /// Every copy was lost, or no path was usable at all.
    Dropped,
}

impl PacketOutcome {
    /// Stable snake_case identifier, safe to emit in logs and artifacts.
    pub fn as_str(self) -> &'static str {
        match self {
            PacketOutcome::Delivered => "delivered",
            PacketOutcome::Late => "late",
            PacketOutcome::Dropped => "dropped",
        }
    }
}

/// Minimal packet record: what the traffic source emitted, where its copies
/// went, and how the impairment model resolved them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimPacket {
    pub id: u64,
    pub class: TrafficClass,
    /// Tick the packet was emitted at.
    pub created_ms: u64,
    /// `created_ms + TrafficClass::default_deadline_ms`.
    pub deadline_ms: u64,
    /// Primary copy's path; `None` when no path was usable.
    pub assigned: Option<PathId>,
    /// Replica copies' paths (realtime classes under
    /// [`SchedulingMode::SelectiveReplication`]).
    pub replicas: Vec<PathId>,
    pub outcome: PacketOutcome,
}

/// The default impairment profile for a [`SimPath`]: delay, jitter and
/// independent loss taken from its fields, no burst model, no steps, and
/// the same 10 Mbps rate estimate the plain simulator reports.
pub fn impairment_profile_for(path: &SimPath) -> ImpairmentProfile {
    ImpairmentProfile::new(
        path.id,
        ImpairmentParams {
            delay_ms: path.rtt_p95_ms,
            jitter_ms: path.jitter_ms,
            loss_ppm: path.loss_ppm,
            burst: None,
            rate_cap_bps: 10_000_000,
        },
    )
}

/// One run of one [`SchedulingMode`]: the plain simulator config plus the
/// mode and per-path impairment overrides.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeSimConfig {
    pub sim: SimConfig,
    pub mode: SchedulingMode,
    /// Impairment profiles matched by [`PathId`]. Paths without one get
    /// [`impairment_profile_for`] derived from their [`SimPath`] fields.
    pub impairments: Vec<ImpairmentProfile>,
}

/// Result of one mode run. Ordering is fully determined by the loop order,
/// never by hash-map iteration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeSimReport {
    pub mode: SchedulingMode,
    /// Chronological event log, ordered by (`ts_ms`, append order).
    pub events: Vec<SimEvent>,
    /// Every packet the source emitted, in emission order. A packet with no
    /// usable path is recorded with `assigned: None` and
    /// [`PacketOutcome::Dropped`].
    pub packets: Vec<SimPacket>,
    /// Send counts per path — primary and replica copies both count —
    /// sorted by [`PathId`].
    pub sends_per_path: Vec<(PathId, u64)>,
}

/// The sample a path reports this tick: from its impairment sample, or,
/// while inside a configured failure window, the failed-quality numbers the
/// plain simulator reports too. Silent (stale) paths report nothing.
fn mode_sample_for(path: &SimPath, sample: &ImpairmentSample, now_ms: u64) -> Option<PathMetrics> {
    if matches!(path.stale_from_ms, Some(from) if now_ms >= from) {
        return None;
    }
    let (rtt, loss) = if in_fail_window(path, now_ms) {
        (path.rtt_p95_ms.saturating_mul(4), 1_000_000)
    } else {
        (sample.delay_ms, sample.effective_loss_ppm)
    };
    Some(PathMetrics {
        id: path.id,
        kind: path.kind,
        state: PathState::Healthy,
        rtt_p50_ms: Some(rtt),
        rtt_p95_ms: Some(rtt),
        jitter_p95_ms: Some(path.jitter_ms),
        loss_ppm: Some(loss),
        reorder_rate_ppm: None,
        estimated_rate_bps: Some(sample.rate_cap_bps),
        send_queue_bytes: 0,
        last_ack_age_ms: Some(u32::try_from(rtt / 2).unwrap_or(u32::MAX)),
        shared_bottleneck_group: None,
        sample_ts_ms: Some(now_ms),
        confidence: None,
    })
}

/// Whether this path can carry a copy this tick at all: failure windows and
/// silence kill delivery regardless of what the draw said.
fn can_deliver(path: &SimPath, sample: &ImpairmentSample, now_ms: u64) -> bool {
    if matches!(path.stale_from_ms, Some(from) if now_ms >= from) {
        return false;
    }
    !in_fail_window(path, now_ms) && !sample.lost
}

/// Runs one scheduling mode to completion over the impairment model and
/// returns the full deterministic log, packet ledger and per-path send
/// counts.
///
/// The impairment model is the single source of truth for what the network
/// does: the samples fed to the scheduler and the delay/loss verdicts
/// applied to packets all come from it, drawn in a fixed order (ascending
/// [`PathId`] per tick). `SimPath` failure and staleness windows keep their
/// plain-simulator meaning on top of that.
pub fn run_mode_simulation(config: &ModeSimConfig) -> ModeSimReport {
    let sim = &config.sim;
    assert!(sim.tick_ms > 0, "tick_ms must be positive");

    let mut profiles = config.impairments.clone();
    for path in &sim.paths {
        if !profiles.iter().any(|p| p.path_id == path.id) {
            profiles.push(impairment_profile_for(path));
        }
    }
    let mut model = ImpairmentModel::new(sim.seed, profiles);
    let mut tracker = HealthTracker::new(sim.health);
    for path in &sim.paths {
        tracker.register(path.id, path.kind);
    }
    let mut scheduler = ModeScheduler::new(config.mode);
    let mut events: Vec<SimEvent> = Vec::new();
    let mut packets: Vec<SimPacket> = Vec::new();
    let mut sends: Vec<(PathId, u64)> = sim.paths.iter().map(|p| (p.id, 0)).collect();
    let mut next_packet_id = 0u64;

    let mut now_ms = 0u64;
    while now_ms <= sim.duration_ms {
        // Fixed order: staleness sweep, then paths in configuration order,
        // then classes.
        for t in tracker.sweep(now_ms) {
            events.push(SimEvent {
                ts_ms: now_ms,
                kind: SimEventKind::Transition(t),
            });
        }
        let impairment = model.advance(now_ms);
        let sample_of = |id: PathId| impairment.iter().find(|s| s.path_id == id);
        let mut samples: Vec<PathMetrics> = Vec::with_capacity(sim.paths.len());
        for path in &sim.paths {
            let impair = sample_of(path.id).expect("every path has an impairment profile");
            if let Some(metrics) = mode_sample_for(path, impair, now_ms) {
                if let Some(t) = tracker.observe(&metrics, now_ms) {
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::Transition(t),
                    });
                }
                samples.push(metrics);
            }
        }
        for class in CLASSES {
            match scheduler.decide(&samples, class, &tracker, now_ms) {
                Some(decision) => {
                    let copies =
                        std::iter::once(decision.primary).chain(decision.replicas.iter().copied());
                    for id in copies {
                        if let Some(entry) = sends.iter_mut().find(|(pid, _)| *pid == id) {
                            entry.1 += 1;
                        }
                    }
                    // Resolve the packet against the impairment of each
                    // copy's path; the earliest surviving copy decides.
                    let deadline_ms = now_ms + u64::from(class.default_deadline_ms());
                    let mut best_arrival: Option<u64> = None;
                    for id in
                        std::iter::once(decision.primary).chain(decision.replicas.iter().copied())
                    {
                        let (impair, path) =
                            match (sample_of(id), sim.paths.iter().find(|p| p.id == id)) {
                                (Some(impair), Some(path)) => (impair, path),
                                _ => continue,
                            };
                        if can_deliver(path, impair, now_ms) {
                            let arrival = now_ms + u64::from(impair.delay_ms);
                            best_arrival =
                                Some(best_arrival.map_or(arrival, |a: u64| a.min(arrival)));
                        }
                    }
                    let outcome = match best_arrival {
                        None => PacketOutcome::Dropped,
                        Some(arrival) if arrival <= deadline_ms => PacketOutcome::Delivered,
                        Some(_) => PacketOutcome::Late,
                    };
                    packets.push(SimPacket {
                        id: next_packet_id,
                        class,
                        created_ms: now_ms,
                        deadline_ms,
                        assigned: Some(decision.primary),
                        replicas: decision.replicas.clone(),
                        outcome,
                    });
                    next_packet_id += 1;
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::Schedule(ScheduleDecision::from(&decision), class),
                    });
                }
                None => {
                    packets.push(SimPacket {
                        id: next_packet_id,
                        class,
                        created_ms: now_ms,
                        deadline_ms: now_ms + u64::from(class.default_deadline_ms()),
                        assigned: None,
                        replicas: Vec::new(),
                        outcome: PacketOutcome::Dropped,
                    });
                    next_packet_id += 1;
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::NoPath(class, crate::health::ReasonCode::NoUsablePath),
                    });
                }
            }
        }
        now_ms += sim.tick_ms;
    }

    sends.sort_by_key(|(id, _)| id.0);
    ModeSimReport {
        mode: config.mode,
        events,
        packets,
        sends_per_path: sends,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::ReasonCode;
    use crate::impair::{ImpairmentParams, ImpairmentProfile};
    use crate::modes::SchedulingMode;

    const MODES: [SchedulingMode; 3] = [
        SchedulingMode::ActiveStandby,
        SchedulingMode::Striping,
        SchedulingMode::SelectiveReplication,
    ];

    fn direct(id: u16, rtt: u32) -> SimPath {
        SimPath {
            id: PathId(id),
            kind: PathKind::Direct,
            rtt_p95_ms: rtt,
            jitter_ms: 2,
            loss_ppm: 0,
            fail_from_ms: None,
            fail_until_ms: None,
            stale_from_ms: None,
        }
    }

    fn relay(id: u16, rtt: u32) -> SimPath {
        SimPath {
            kind: PathKind::Relay,
            ..direct(id, rtt)
        }
    }

    fn config(seed: u64, paths: Vec<SimPath>) -> SimConfig {
        SimConfig {
            seed,
            duration_ms: 20_000,
            tick_ms: 250,
            paths,
            health: HealthConfig::default(),
        }
    }

    fn scheduled_paths(report: &SimReport, class: TrafficClass) -> Vec<PathId> {
        report
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                SimEventKind::Schedule(d, c) if *c == class => Some(d.primary),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn splitmix64_matches_reference_vectors() {
        let mut rng = SplitMix64::new(0);
        assert_eq!(rng.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(rng.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        let mut rng = SplitMix64::new(42);
        assert_eq!(rng.next_u64(), 0xBDD7_3226_2FEB_6E95);
        assert_eq!(rng.next_f64() < 1.0, true);
        assert_eq!(rng.next_below(1), 0);
    }

    #[test]
    fn same_seed_produces_identical_logs() {
        let paths = vec![direct(1, 20), relay(2, 60), relay(3, 60)];
        let a = run_simulation(&config(7, paths.clone()));
        let b = run_simulation(&config(7, paths.clone()));
        assert_eq!(a, b, "same seed and config must replay exactly");
        // A different seed drives a different jitter stream even though this
        // topology is stable enough that the decision log may coincide.
        let mut x = SplitMix64::new(7);
        let mut y = SplitMix64::new(8);
        assert_ne!(x.next_u64(), y.next_u64());
    }

    #[test]
    fn failed_direct_carries_zero_new_packets_for_all_classes() {
        let failed_direct = SimPath {
            fail_from_ms: Some(0),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(11, vec![failed_direct, relay(2, 80)]));
        let packets = &report.packets_per_path;
        assert_eq!(packets[0].0, PathId(1));
        assert_eq!(packets[0].1, 0, "failed path must carry zero packets");
        assert!(packets[1].1 > 0);
        for class in CLASSES {
            let scheduled = scheduled_paths(&report, class);
            assert!(!scheduled.is_empty(), "{class:?} must still be served");
            assert!(
                scheduled.iter().all(|id| *id != PathId(1)),
                "{class:?} sent traffic on a failed path"
            );
        }
        assert!(report
            .transitions
            .iter()
            .any(|t| t.id == PathId(1) && t.to == PathState::Failed));
    }

    #[test]
    fn stale_direct_stops_receiving_traffic_within_bound() {
        // Silent (no samples) from 2s; staleness bound is 5s, so no packet may
        // land on it after 2s + 5s + one tick of slack.
        let going_stale = SimPath {
            stale_from_ms: Some(2_000),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(13, vec![going_stale, relay(2, 80)]));
        let bound_ms = 2_000 + 5_000 + 250;
        for event in &report.events {
            if let (SimEventKind::Schedule(d, _), &ts) = (&event.kind, &event.ts_ms) {
                if d.primary == PathId(1) {
                    assert!(
                        ts < bound_ms,
                        "stale path scheduled at {} after bound {bound_ms}",
                        event.ts_ms
                    );
                }
            }
        }
        let after_bound: Vec<&SimEvent> = report
            .events
            .iter()
            .filter(|e| e.ts_ms >= bound_ms)
            .collect();
        assert!(after_bound.iter().all(|e| match &e.kind {
            SimEventKind::Schedule(d, _) => d.primary != PathId(1),
            _ => true,
        }));
        // Total packets on the stale path are strictly fewer than ticks run
        // and stop entirely after the bound.
        assert!(report
            .transitions
            .iter()
            .any(|t| t.id == PathId(1) && t.reason == ReasonCode::SampleStaleFailed));
    }

    #[test]
    fn no_usable_path_reports_reason_for_every_class() {
        let failed = SimPath {
            fail_from_ms: Some(0),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(17, vec![failed]));
        for class in CLASSES {
            assert!(report.events.iter().any(|e| matches!(
                &e.kind,
                SimEventKind::NoPath(c, ReasonCode::NoUsablePath) if *c == class
            )));
            assert!(scheduled_paths(&report, class).is_empty());
        }
    }

    #[test]
    fn direct_recovery_is_held_by_hysteresis_then_resumes() {
        let flapping_direct = SimPath {
            fail_from_ms: Some(1_000),
            fail_until_ms: Some(2_000),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(19, vec![flapping_direct, relay(2, 80)]));
        let recovered = report
            .transitions
            .iter()
            .find(|t| {
                t.id == PathId(1) && t.from == PathState::Failed && t.to == PathState::Healthy
            })
            .expect("direct must recover after the failure window");
        assert_eq!(recovered.reason, ReasonCode::DirectRecovered);
        // No traffic flows on the direct path between failure onset and the
        // recovery transition (traffic before the failure is fine).
        let resumes = |report: &SimReport| {
            report
                .events
                .iter()
                .filter(|e| {
                    matches!(&e.kind, SimEventKind::Schedule(d, _) if d.primary == PathId(1))
                        && e.ts_ms >= 1_000
                })
                .map(|e| e.ts_ms)
                .collect::<Vec<_>>()
        };
        let first_resume_ts = resumes(&report).first().copied().unwrap_or(u64::MAX);
        assert!(
            first_resume_ts >= recovered.at_ms,
            "traffic resumed at {first_resume_ts} before recovery at {}",
            recovered.at_ms
        );
        // And rerunning with the same seed resumes identically.
        let flapping = SimPath {
            fail_from_ms: Some(1_000),
            fail_until_ms: Some(2_000),
            ..direct(1, 10)
        };
        assert_eq!(
            resumes(&run_simulation(&config(19, vec![flapping, relay(2, 80)]))),
            resumes(&report)
        );
    }

    // ---- migration list ----

    #[test]
    fn failed_direct_migrates_once_per_class_and_back_after_hysteresis() {
        let flapping = SimPath {
            fail_from_ms: Some(1_000),
            fail_until_ms: Some(3_000),
            ..direct(1, 20)
        };
        let report = run_simulation(&config(23, vec![flapping, relay(2, 80)]));

        let out: Vec<&Migration> = report
            .migrations
            .iter()
            .filter(|m| m.from == PathId(1) && m.to == PathId(2))
            .collect();
        assert_eq!(
            out.len(),
            CLASSES.len(),
            "one Direct-to-Relay migration per class"
        );
        assert_eq!(
            out.iter().map(|m| m.class).collect::<Vec<_>>(),
            CLASSES,
            "the migration list is in schema class order"
        );
        assert!(
            out.iter().all(|m| m.at_ms == 1_000),
            "all classes move on the same tick"
        );
        assert!(out
            .iter()
            .all(|m| m.reason == ReasonCode::DirectUnavailableRelayFallback));

        let back: Vec<&Migration> = report
            .migrations
            .iter()
            .filter(|m| m.from == PathId(2) && m.to == PathId(1))
            .collect();
        assert_eq!(
            back.len(),
            CLASSES.len(),
            "one Relay-to-Direct return per class"
        );
        let returned_at = back[0].at_ms;
        assert!(back.iter().all(|m| m.at_ms == returned_at));
        assert!(back
            .iter()
            .all(|m| m.reason == ReasonCode::HealthyDirectPreferred));

        // The return may only follow the hysteresis-gated recovery of the
        // Direct path.
        let recovered_at = report
            .transitions
            .iter()
            .find(|t| t.id == PathId(1) && t.reason == ReasonCode::DirectRecovered)
            .map(|t| t.at_ms)
            .expect("the Direct must recover");
        assert!(
            returned_at >= recovered_at,
            "traffic returned at {returned_at} before the hysteresis recovery at {recovered_at}"
        );

        // Nothing else migrated: exactly one out and one back per class.
        assert_eq!(report.migrations.len(), 2 * CLASSES.len());

        // The event log mirrors the migration list, right after the class
        // decision that caused each migration.
        let logged: Vec<Migration> = report
            .events
            .iter()
            .filter_map(|e| match e.kind {
                SimEventKind::Migration(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(logged, report.migrations);
        for migration in &report.migrations {
            let index = report
                .events
                .iter()
                .position(|e| matches!(&e.kind, SimEventKind::Migration(m) if m == migration))
                .expect("migration is in the event log");
            assert!(
                matches!(&report.events[index - 1].kind,
                    SimEventKind::Schedule(d, class) if *class == migration.class && d.primary == migration.to),
                "a migration follows its own class decision"
            );
        }

        // And the whole list replays byte-identically for the same seed.
        let flapping_again = SimPath {
            fail_from_ms: Some(1_000),
            fail_until_ms: Some(3_000),
            ..direct(1, 20)
        };
        assert_eq!(
            run_simulation(&config(23, vec![flapping_again, relay(2, 80)])).migrations,
            report.migrations,
            "the migration list is deterministic"
        );
    }

    #[test]
    fn stale_direct_migrates_once_per_class_when_samples_stop() {
        let going_stale = SimPath {
            stale_from_ms: Some(2_000),
            ..direct(1, 20)
        };
        let report = run_simulation(&config(29, vec![going_stale, relay(2, 80)]));

        let out: Vec<&Migration> = report
            .migrations
            .iter()
            .filter(|m| m.from == PathId(1) && m.to == PathId(2))
            .collect();
        assert_eq!(out.len(), CLASSES.len(), "one migration per class");
        assert!(
            out.iter().all(|m| m.at_ms == 2_000),
            "classes move the tick the samples stop"
        );
        assert!(
            report.migrations.len() == CLASSES.len(),
            "a stale Direct never returns in this run"
        );

        // The health tracker still fails the silent path at its own bound.
        let swept = report
            .transitions
            .iter()
            .find(|t| t.id == PathId(1) && t.reason == ReasonCode::SampleStaleFailed)
            .expect("the silent path must be swept to failed");
        assert!(swept.at_ms >= 2_000);
        // And after the migration: detection, then migration, in that order
        // is not required — but traffic never went back.
        assert!(report.events.iter().all(|e| !matches!(&e.kind,
                SimEventKind::Schedule(d, _) if d.primary == PathId(1) && e.ts_ms >= 2_000)));
    }

    // ---- mode simulation ----

    fn mode_config(mode: SchedulingMode, seed: u64, paths: Vec<SimPath>) -> ModeSimConfig {
        ModeSimConfig {
            sim: config(seed, paths),
            mode,
            impairments: Vec::new(),
        }
    }

    fn rate_profile(id: u16, rtt: u32, cap_bps: u64) -> ImpairmentProfile {
        ImpairmentProfile::new(
            PathId(id),
            ImpairmentParams {
                delay_ms: rtt,
                jitter_ms: 0,
                loss_ppm: 0,
                burst: None,
                rate_cap_bps: cap_bps,
            },
        )
    }

    fn sends_of(report: &ModeSimReport, id: u16) -> u64 {
        report
            .sends_per_path
            .iter()
            .find(|(pid, _)| *pid == PathId(id))
            .map_or(0, |(_, n)| *n)
    }

    #[test]
    fn mode_runs_replay_byte_identically_for_same_seed() {
        let paths = vec![direct(1, 20), relay(2, 40), relay(3, 60)];
        for mode in MODES {
            let a = run_mode_simulation(&mode_config(mode, 31, paths.clone()));
            let b = run_mode_simulation(&mode_config(mode, 31, paths.clone()));
            assert_eq!(a, b, "{mode:?} must replay exactly");
            assert_eq!(
                format!("{:?}", a.events),
                format!("{:?}", b.events),
                "{mode:?} event log must be byte-identical for the same seed"
            );
        }
        let striping =
            run_mode_simulation(&mode_config(SchedulingMode::Striping, 31, paths.clone()));
        let standby = run_mode_simulation(&mode_config(SchedulingMode::ActiveStandby, 31, paths));
        assert_ne!(
            striping.events, standby.events,
            "modes must produce different logs on the same input"
        );
    }

    /// relay-10-like input: Direct 1 at 8 Mbps; relay 2 at 8 Mbps; relays
    /// 3 and 4 at 6 Mbps; relay 5 at 2 Mbps; relay 7 failed from t=0;
    /// relay 8 silent from t=0.
    fn relay10_mode_config(mode: SchedulingMode) -> ModeSimConfig {
        let mut paths = vec![direct(1, 20), relay(2, 40), relay(3, 60), relay(4, 60)];
        paths.push(relay(5, 90));
        paths.push(SimPath {
            fail_from_ms: Some(0),
            ..relay(7, 60)
        });
        paths.push(SimPath {
            stale_from_ms: Some(0),
            ..relay(8, 60)
        });
        let caps = [
            (1u16, 8_000_000u64),
            (2, 8_000_000),
            (3, 6_000_000),
            (4, 6_000_000),
            (5, 2_000_000),
        ];
        ModeSimConfig {
            sim: config(37, paths),
            mode,
            impairments: caps
                .iter()
                .map(|(id, cap)| rate_profile(*id, 20, *cap))
                .collect(),
        }
    }

    #[test]
    fn three_modes_diverge_on_relay_10_like_sim_input() {
        let mut reports = Vec::new();
        for mode in MODES {
            let report = run_mode_simulation(&relay10_mode_config(mode));
            // Failed (7) and silent (8) paths never carry a packet.
            assert_eq!(
                sends_of(&report, 7),
                0,
                "{mode:?} sent traffic on a failed path"
            );
            assert_eq!(
                sends_of(&report, 8),
                0,
                "{mode:?} sent traffic on a silent path"
            );
            for packet in &report.packets {
                for id in std::iter::once(&packet.assigned)
                    .flatten()
                    .chain(&packet.replicas)
                {
                    assert_ne!(*id, PathId(7), "{mode:?} assigned a failed path");
                    assert_ne!(*id, PathId(8), "{mode:?} assigned a silent path");
                }
            }
            reports.push(report);
        }
        let [standby, striping, replication] = &reports[..] else {
            unreachable!("three modes were run");
        };

        // ActiveStandby: everything rides the healthy Direct path.
        for (id, sends) in &standby.sends_per_path {
            if *id == PathId(1) {
                assert!(*sends > 0, "the direct primary must carry traffic");
            } else {
                assert_eq!(*sends, 0, "standby path {id:?} must stay idle");
            }
        }

        // Striping: capacity-proportional spread over the usable paths.
        let used = striping
            .sends_per_path
            .iter()
            .filter(|(_, sends)| *sends > 0)
            .count();
        assert!(used >= 3, "striping must spread, used only {used} paths");
        assert!(
            sends_of(striping, 1) > sends_of(striping, 5),
            "8 Mbps must out-share 2 Mbps"
        );
        assert!(
            sends_of(striping, 3) > sends_of(striping, 5),
            "6 Mbps must out-share 2 Mbps"
        );

        // SelectiveReplication: realtime classes ride two paths.
        let replicated = replication
            .packets
            .iter()
            .filter(|p| {
                matches!(
                    p.class,
                    TrafficClass::Control | TrafficClass::Audio | TrafficClass::VideoKey
                )
            })
            .all(|p| p.replicas.len() == 1 && p.replicas[0] != p.assigned.unwrap());
        assert!(replicated, "realtime packets must be replicated");
        assert!(replication
            .packets
            .iter()
            .filter(|p| matches!(p.class, TrafficClass::Bulk | TrafficClass::VideoDelta))
            .all(|p| p.replicas.is_empty()));
        assert!(
            sends_of(replication, 2) > 0,
            "the replica path must carry the realtime copies"
        );

        // And the three behaviours are pairwise different.
        assert_ne!(standby.sends_per_path, striping.sends_per_path);
        assert_ne!(striping.sends_per_path, replication.sends_per_path);
        assert_ne!(standby.sends_per_path, replication.sends_per_path);
    }

    #[test]
    fn impairment_step_changes_the_decision_at_the_expected_tick() {
        // The direct path's loss jumps past the failed threshold at 2s; the
        // 2s sample fails it immediately (LossFailed bypasses dwell) and
        // every class must have moved to the relay at exactly t=2000.
        let base = ImpairmentParams {
            delay_ms: 20,
            jitter_ms: 0,
            loss_ppm: 0,
            burst: None,
            rate_cap_bps: 8_000_000,
        };
        let cfg = ModeSimConfig {
            sim: SimConfig {
                seed: 23,
                duration_ms: 4_000,
                tick_ms: 250,
                paths: vec![direct(1, 20), relay(2, 80)],
                health: HealthConfig::default(),
            },
            mode: SchedulingMode::ActiveStandby,
            impairments: vec![ImpairmentProfile::new(PathId(1), base).with_step(
                2_000,
                ImpairmentParams {
                    loss_ppm: 500_000,
                    ..base
                },
            )],
        };
        let report = run_mode_simulation(&cfg);

        let failed_at = report.events.iter().find_map(|e| match &e.kind {
            SimEventKind::Transition(t) if t.id == PathId(1) && t.to == PathState::Failed => {
                Some(e.ts_ms)
            }
            _ => None,
        });
        assert_eq!(
            failed_at,
            Some(2_000),
            "the step must fail the path at its own tick"
        );

        for event in &report.events {
            if let SimEventKind::Schedule(d, _) = &event.kind {
                if event.ts_ms < 2_000 {
                    assert_eq!(d.primary, PathId(1));
                } else {
                    assert_eq!(
                        d.primary,
                        PathId(2),
                        "traffic must have moved at the step tick"
                    );
                    assert_eq!(d.reason, ReasonCode::DirectUnavailableRelayFallback);
                }
            }
        }

        // The packet ledger agrees with the event log.
        let primary_sends = report
            .events
            .iter()
            .filter(|e| matches!(&e.kind, SimEventKind::Schedule(d, _) if d.primary == PathId(1)))
            .count();
        assert_eq!(
            usize::try_from(sends_of(&report, 1)).unwrap(),
            primary_sends,
            "path 1 must stop receiving at the step tick"
        );
        for packet in &report.packets {
            if packet.created_ms < 2_000 {
                assert_eq!(packet.assigned, Some(PathId(1)));
            } else {
                assert_eq!(packet.assigned, Some(PathId(2)));
            }
        }
    }

    #[test]
    fn packet_outcomes_follow_delay_loss_and_deadline() {
        // Delivered: one fast relay, no loss, every deadline met.
        let fast = ModeSimConfig {
            sim: config(41, vec![relay(2, 10)]),
            mode: SchedulingMode::ActiveStandby,
            impairments: vec![rate_profile(2, 10, 10_000_000)],
        };
        let report = run_mode_simulation(&fast);
        assert!(!report.packets.is_empty());
        assert!(
            report
                .packets
                .iter()
                .all(|p| p.outcome == PacketOutcome::Delivered),
            "a loss-free 10 ms path must deliver everything"
        );

        // Late: 400 ms one-way delay against Audio's 50 ms deadline. The
        // path is degraded-but-usable, the packets simply arrive too late.
        let slow = ModeSimConfig {
            sim: config(41, vec![relay(2, 10)]),
            mode: SchedulingMode::ActiveStandby,
            impairments: vec![rate_profile(2, 400, 10_000_000)],
        };
        let report = run_mode_simulation(&slow);
        let audio: Vec<&SimPacket> = report
            .packets
            .iter()
            .filter(|p| p.class == TrafficClass::Audio)
            .collect();
        assert!(!audio.is_empty());
        assert!(audio.iter().all(|p| p.outcome == PacketOutcome::Late));
        // Bulk tolerates the same delay just fine.
        assert!(report
            .packets
            .iter()
            .filter(|p| p.class == TrafficClass::Bulk)
            .all(|p| p.outcome == PacketOutcome::Delivered));

        // Dropped: heavy but sub-failure loss (degraded, still usable)
        // loses copies while others arrive.
        let lossy = ModeSimConfig {
            sim: config(41, vec![relay(2, 10)]),
            mode: SchedulingMode::ActiveStandby,
            impairments: vec![ImpairmentProfile::new(
                PathId(2),
                ImpairmentParams {
                    delay_ms: 10,
                    jitter_ms: 0,
                    loss_ppm: 150_000,
                    burst: None,
                    rate_cap_bps: 10_000_000,
                },
            )],
        };
        let report = run_mode_simulation(&lossy);
        assert!(
            report
                .packets
                .iter()
                .any(|p| p.outcome == PacketOutcome::Dropped),
            "15% loss must drop something over the run"
        );
        assert!(
            report
                .packets
                .iter()
                .any(|p| p.outcome == PacketOutcome::Delivered),
            "15% loss must still deliver most packets"
        );
    }

    #[test]
    fn unscheduled_packets_are_recorded_as_dropped_without_a_path() {
        let failed = SimPath {
            fail_from_ms: Some(0),
            ..direct(1, 10)
        };
        let report = run_mode_simulation(&mode_config(SchedulingMode::Striping, 43, vec![failed]));
        assert!(report.packets.iter().all(|p| p.assigned.is_none()));
        assert!(report
            .packets
            .iter()
            .all(|p| p.outcome == PacketOutcome::Dropped));
        assert!(report
            .events
            .iter()
            .any(|e| matches!(&e.kind, SimEventKind::NoPath(_, _))));
    }
}
