//! The benchmark matrix runner: every matrix cell through the simulator,
//! its event stream folded into per-run summaries, the summaries
//! aggregated across runs.
//!
//! A cell run is exactly a lab run with two extra axes: the impairment
//! profile supplies the network parameters ([`crate::matrix`]) and the
//! [`SchedulingMode`] supplies the scheduler. What a run contributes is
//! its event stream — `run_start`, the mapped scheduler events,
//! `run_end` — folded by [`summarize_events`], so every metric below
//! traces to a simulator event. Nothing is added: there are no RTTs, no
//! byte counts and no packet-outcome figures here, because the event
//! schema carries none.
//!
//! Aggregation is [`crate::stats::aggregate`] over the per-run
//! summaries, the same statistics `summary.json` folds use. Identical
//! inputs give byte-identical output: no clock is read, no map is
//! iterated, and every statistic passes through [`format_stat`].
//!
//! A cell can run a traffic workload (`network-lab/scenarios/
//! workloads.json`, [`crate::workload`]) instead of the default
//! pattern, which is every class emitting one packet every tick. The
//! scheduler still decides per tick and class — class decisions are
//! independent of each other and health is driven by path samples, not
//! by traffic — so a workload run keeps the exact network behavior of
//! the same seed and folds the workload on top: only ticks where the
//! workload actually emits packets for a class produce that class's
//! decision or drop event, with the folded packet count and bytes
//! recorded in the event's `detail`. Nothing else changes: transitions,
//! `run_start` and `run_end` are unaffected, and the run seeds stay
//! `base_seed + run_index` (each run seeds its workload stream the
//! same way).
//!
//! Run seeds are derived from the cell's base seed (the fixture's
//! `seed`, or the fallback when it names none) as
//! `base_seed + run_index`, so the N runs of a cell differ exactly in
//! their RNG stream and the whole report replays deterministically for
//! a fixed seed and run count.

use core::fmt;
use std::path::{Path, PathBuf};

use nearrtc_core::PathMetrics;
use nearrtc_scheduler::{
    run_mode_simulation, HealthConfig, ImpairmentParams, ImpairmentProfile, ImpairmentStep,
    ModeSimConfig, ModeSimReport, SchedulingMode, SimConfig, SimEventKind, SimPath,
};

use crate::events::{Event, EventKind, EVENT_SCHEMA_VERSION};
use crate::fixtures::{ImpairmentWindow, Scenario};
use crate::json::Json;
use crate::matrix::{Matrix, MatrixCell, MatrixProfile};
use crate::report::{escape_html, summarize_events, Summary};
use crate::run::{map_sim_event, SIM_DURATION_MS, SIM_TICK_MS};
use crate::stats::{aggregate, format_stat, MetricStats, StatsReport};
use crate::workload::{WorkloadMask, WorkloadSpec};

/// The bench schema this crate writes.
pub const BENCH_SCHEMA_VERSION: u32 = 1;

/// The loss figure a fixture failure window reports while it is active:
/// the same total-loss constant the simulator's own failure-window
/// samples report (`SimPath` failure semantics in `nearrtc_scheduler`).
pub const FAILED_SAMPLE_LOSS_PPM: u32 = 1_000_000;

/// Why the bench could not run or its artifacts could not be written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BenchError {
    /// The matrix could not be loaded.
    Matrix(crate::matrix::MatrixError),
    /// An artifact file could not be written.
    Io(String),
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BenchError::Matrix(e) => write!(f, "{e}"),
            BenchError::Io(msg) => write!(f, "cannot write bench artifact: {msg}"),
        }
    }
}

impl std::error::Error for BenchError {}

impl From<crate::matrix::MatrixError> for BenchError {
    fn from(e: crate::matrix::MatrixError) -> BenchError {
        BenchError::Matrix(e)
    }
}

/// The seed of one run of a cell: the cell's base seed advanced by the
/// run index, so every run sees an independent RNG stream and the whole
/// sequence is reproducible from `base_seed` alone.
pub fn run_seed(base_seed: u64, run_index: usize) -> u64 {
    base_seed.wrapping_add(run_index as u64)
}

/// Whether `now_ms` sits inside any of the fixture's declared failure
/// windows (`from_ms` inclusive, `until_ms` exclusive).
fn window_covered(windows: &[ImpairmentWindow], now_ms: u64) -> bool {
    windows
        .iter()
        .any(|w| now_ms >= w.from_ms && now_ms < w.until_ms)
}

/// The impairment parameters one path runs under at `now_ms`: the
/// profile's parameters in force at that time, with two fixture-owned
/// refinements on top.
///
/// - A path the fixture measured keeps its measured
///   `estimated_rate_bps` as the rate cap; the profile's rate applies to
///   the paths the fixture leaves unmeasured. A measured rate is a
///   property of the path, not of the access profile.
/// - While a fixture-declared failure window is active, the path reports
///   [`FAILED_SAMPLE_LOSS_PPM`], mirroring the simulator's own
///   failure-window samples.
pub fn cell_params(
    scenario: &Scenario,
    path: &PathMetrics,
    profile: &MatrixProfile,
    now_ms: u64,
) -> ImpairmentParams {
    let mut params = profile.params_at(now_ms);
    if let Some(rate) = path.estimated_rate_bps {
        params.rate_cap_bps = rate;
    }
    let windows = fixture_windows(scenario, path.id);
    if window_covered(windows, now_ms) {
        params.loss_ppm = FAILED_SAMPLE_LOSS_PPM;
    }
    params
}

/// The declared failure windows of one fixture path, or an empty slice.
fn fixture_windows(scenario: &Scenario, path_id: nearrtc_core::PathId) -> &[ImpairmentWindow] {
    scenario
        .impairment_for(path_id)
        .map(|impairment| impairment.fail_windows.as_slice())
        .unwrap_or(&[])
}

/// The impairment schedule one fixture path runs under: the profile's
/// parameters, with every change point — the N05 step and each fixture
/// window boundary — materialized as a step, so the schedule is a plain
/// list and replays byte-identically. Breakpoints where nothing changes
/// are not emitted.
pub fn impairment_profile_for_path(
    scenario: &Scenario,
    path: &PathMetrics,
    profile: &MatrixProfile,
) -> ImpairmentProfile {
    let mut change_times: Vec<u64> = fixture_windows(scenario, path.id)
        .iter()
        .flat_map(|w| [w.from_ms, w.until_ms])
        .collect();
    if let Some(step) = &profile.step {
        change_times.push(step.at_ms);
    }
    change_times.retain(|t| *t > 0); // time zero is the initial set
    change_times.sort_unstable();
    change_times.dedup();

    let initial = cell_params(scenario, path, profile, 0);
    let mut steps = Vec::new();
    let mut last = initial;
    for at_ms in change_times {
        let params = cell_params(scenario, path, profile, at_ms);
        if params != last {
            steps.push(ImpairmentStep { at_ms, params });
            last = params;
        }
    }
    ImpairmentProfile {
        path_id: path.id,
        initial,
        steps,
    }
}

/// One fixture path as a simulated path under `profile`. The fixture's
/// declared staleness time is kept; failure windows are not carried
/// here, they live on the impairment schedule.
fn sim_path_for(scenario: &Scenario, path: &PathMetrics, profile: &MatrixProfile) -> SimPath {
    SimPath {
        id: path.id,
        kind: path.kind,
        rtt_p95_ms: profile.initial.delay_ms,
        jitter_ms: profile.initial.jitter_ms,
        loss_ppm: profile.initial.loss_ppm,
        fail_from_ms: None,
        fail_until_ms: None,
        stale_from_ms: scenario
            .impairment_for(path.id)
            .and_then(|impairment| impairment.stale_from_ms),
    }
}

/// The [`ModeSimConfig`] one cell runs under: the fixture topology, the
/// profile impairment, the mode, one run's seed, the shared run
/// constants, and the default health configuration.
pub fn cell_config(
    scenario: &Scenario,
    profile: &MatrixProfile,
    mode: SchedulingMode,
    seed: u64,
) -> ModeSimConfig {
    let paths = scenario.paths();
    ModeSimConfig {
        sim: SimConfig {
            seed,
            duration_ms: SIM_DURATION_MS,
            tick_ms: SIM_TICK_MS,
            paths: paths
                .iter()
                .map(|path| sim_path_for(scenario, path, profile))
                .collect(),
            health: HealthConfig::default(),
        },
        mode,
        impairments: paths
            .iter()
            .map(|path| impairment_profile_for_path(scenario, path, profile))
            .collect(),
    }
}

/// The event stream of one cell run: `run_start` naming the cell, the
/// mapped scheduler events, `run_end`. The mapping is the lab pipeline's
/// [`map_sim_event`], unchanged.
///
/// With `workload` set, the run uses the workload's traffic pattern
/// instead of the default one (every class, every tick): a tick's
/// class produces its decision or drop event only when the workload
/// mask has traffic for that tick and class, and the folded packet
/// count and bytes ride along in the event's `detail`. The mask is the
/// workload stream folded onto [`SIM_TICK_MS`] by
/// [`WorkloadStream::mask`](crate::workload::WorkloadStream::mask).
pub fn cell_events(
    cell_id: &str,
    profile_id: &str,
    mode: SchedulingMode,
    seed: u64,
    scenario: &Scenario,
    report: &ModeSimReport,
    workload: Option<&WorkloadMask>,
) -> Vec<Event> {
    let mut start_detail = vec![
        ("scenario_id", Json::Str(scenario.scenario_id.clone())),
        ("cell_id", Json::Str(cell_id.to_string())),
        ("profile_id", Json::Str(profile_id.to_string())),
        ("mode", Json::Str(mode.as_str().to_string())),
        ("seed", Json::number(seed)),
        (
            "schema_version",
            Json::number(u64::from(EVENT_SCHEMA_VERSION)),
        ),
    ];
    if let Some(mask) = workload {
        start_detail.push(("workload", Json::Str(mask.name.clone())));
    }
    let mut events = Vec::with_capacity(report.events.len() + 2);
    events.push(Event::new(0, 0, EventKind::RunStart).with_detail(Json::object(start_detail)));
    let mut seq = 1u64;
    for sim_event in &report.events {
        let class = match &sim_event.kind {
            SimEventKind::Schedule(_, class) | SimEventKind::NoPath(class, _) => Some(*class),
            // Transitions and migrations are control-plane events, not
            // traffic: the workload mask never filters them out.
            SimEventKind::Transition(_) | SimEventKind::Migration(_) => None,
        };
        if let (Some(mask), Some(class)) = (workload, class) {
            // No workload traffic for this tick and class: no packet was
            // emitted, so there is no decision or drop to record.
            let Some(traffic) = mask.traffic_at(sim_event.ts_ms, class) else {
                continue;
            };
            let event = map_sim_event(seq, sim_event.ts_ms, &sim_event.kind);
            events.push(event.with_detail(Json::object(vec![
                ("workload_packets", Json::number(traffic.packets)),
                ("workload_bytes", Json::number(traffic.bytes)),
            ])));
        } else {
            events.push(map_sim_event(seq, sim_event.ts_ms, &sim_event.kind));
        }
        seq += 1;
    }
    // The stream closes at the newest event time (0 when the run produced
    // no scheduler events at all), so `t_ms` never decreases.
    let last_t_ms = report.events.last().map_or(0, |e| e.ts_ms);
    events.push(Event::new(seq, last_t_ms, EventKind::RunEnd));
    events
}

/// One aggregated matrix cell.
#[derive(Clone, Debug, PartialEq)]
pub struct BenchCell {
    /// The stable cell id, e.g. `M04-N03-striping`.
    pub id: String,
    /// The fixture's scenario id, e.g. `M04`.
    pub scenario_id: String,
    /// The fixture file name the scenario came from.
    pub fixture: String,
    /// The impairment profile id, e.g. `N03`.
    pub profile_id: String,
    /// The scheduler mode's wire name.
    pub mode: &'static str,
    /// The base seed the runs were derived from: the fixture's `seed`,
    /// or the fallback when the fixture names none.
    pub seed: u64,
    /// How many runs were aggregated.
    pub runs: usize,
    /// Per-metric statistics over the runs' summaries.
    pub stats: StatsReport,
}

impl BenchCell {
    /// The cell as a [`Json`] object with the fixed key order `id,
    /// scenario_id, fixture, profile_id, mode, seed, runs, stats`.
    pub fn to_json(&self) -> Json {
        Json::object(vec![
            ("id", Json::Str(self.id.clone())),
            ("scenario_id", Json::Str(self.scenario_id.clone())),
            ("fixture", Json::Str(self.fixture.clone())),
            ("profile_id", Json::Str(self.profile_id.clone())),
            ("mode", Json::Str(self.mode.to_string())),
            ("seed", Json::number(self.seed)),
            ("runs", Json::number(self.runs as u64)),
            ("stats", self.stats.to_json()),
        ])
    }

    /// Compact JSON form of [`BenchCell::to_json`], one line.
    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }

    /// The named statistic, when this cell's runs produced the metric at
    /// all. A missing metric means no run carried those events.
    pub fn metric(&self, name: &str) -> Option<&MetricStats> {
        self.stats.metrics.iter().find(|m| m.name == name)
    }

    /// One statistic rendered through [`format_stat`]; `zero` when the
    /// metric is absent (no run carried those events).
    pub fn stat_or_zero(&self, name: &str, pick: impl Fn(&MetricStats) -> f64) -> String {
        self.metric(name)
            .map(|m| format_stat(pick(m)))
            .unwrap_or_else(|| "0".to_string())
    }
}

/// The whole bench: every cell of a matrix, run and aggregated.
#[derive(Clone, Debug, PartialEq)]
pub struct BenchReport {
    /// The fallback seed for fixtures that name none.
    pub seed: u64,
    /// How many runs each cell was given.
    pub runs: usize,
    /// The workload every cell ran instead of the default pattern, or
    /// `None` for the default pattern.
    pub workload: Option<String>,
    /// The impairment profiles the cells ran under: `(id, realization
    /// note)` pairs in matrix order, so every number the profiles
    /// contributed is declared in the artifact itself.
    pub profiles: Vec<(String, String)>,
    /// One row per cell, in matrix enumeration order.
    pub cells: Vec<BenchCell>,
}

impl BenchReport {
    /// The report as a [`Json`] object with the fixed key order
    /// `schema_version, seed, runs, workload, profiles, cells`.
    pub fn to_json(&self) -> Json {
        Json::object(vec![
            (
                "schema_version",
                Json::number(u64::from(BENCH_SCHEMA_VERSION)),
            ),
            ("seed", Json::number(self.seed)),
            ("runs", Json::number(self.runs as u64)),
            (
                "workload",
                match &self.workload {
                    Some(name) => Json::Str(name.clone()),
                    None => Json::Null,
                },
            ),
            (
                "profiles",
                Json::Array(
                    self.profiles
                        .iter()
                        .map(|(id, note)| {
                            Json::object(vec![
                                ("id", Json::Str(id.clone())),
                                ("note", Json::Str(note.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "cells",
                Json::Array(self.cells.iter().map(BenchCell::to_json).collect()),
            ),
        ])
    }

    /// Compact JSON form of [`BenchReport::to_json`], one line.
    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }

    /// The scenario ids of the cells, first-seen order.
    fn scenario_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for cell in &self.cells {
            if !ids.contains(&cell.scenario_id) {
                ids.push(cell.scenario_id.clone());
            }
        }
        ids
    }

    /// The profile ids of the cells, first-seen order.
    fn profile_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for cell in &self.cells {
            if !ids.contains(&cell.profile_id) {
                ids.push(cell.profile_id.clone());
            }
        }
        ids
    }

    /// The scheduler mode wire names of the cells, first-seen order.
    fn mode_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = Vec::new();
        for cell in &self.cells {
            if !names.contains(&cell.mode) {
                names.push(cell.mode);
            }
        }
        names
    }

    /// The cell for a `(scenario, profile, mode)` triple, if enumerated.
    fn cell_of(&self, scenario_id: &str, profile_id: &str, mode: &str) -> Option<&BenchCell> {
        self.cells.iter().find(|cell| {
            cell.scenario_id == scenario_id && cell.profile_id == profile_id && cell.mode == mode
        })
    }

    /// The static bench page: tables only, no script, no images and no
    /// external assets. Every dynamic value is HTML-escaped. The mean
    /// values shown in the grids and the P50 values in the cell table
    /// are the same statistics bench.json carries.
    pub fn to_html(&self) -> String {
        let mut out = String::new();
        out.push_str(concat!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<title>NearRTC benchmark matrix</title>\n<style>\n",
            "body{font-family:system-ui,sans-serif;margin:2rem;max-width:80rem;color:#111}\n",
            "table{border-collapse:collapse;margin:1rem 0}\n",
            "th,td{border:1px solid #999;padding:.25rem .5rem;text-align:right}\n",
            "th:first-child,td:first-child{text-align:left}\n",
            "th{background:#eee}caption{font-weight:bold;text-align:left;padding:.25rem 0}\n",
            "</style>\n</head>\n<body>\n<h1>NearRTC benchmark matrix</h1>\n",
            "<p>Every matrix cell &mdash; fixture x impairment profile x scheduler ",
            "mode &mdash; is run through the deterministic scheduler simulation; the ",
            "tables fold the per-run event summaries exactly as bench.json does. No ",
            "metric is invented: a value traces to a simulator event or to the ",
            "statistics computed over those events.</p>\n"
        ));

        out.push_str("<table><caption>Bench</caption>\n<tr><th>Field</th><th>Value</th></tr>\n");
        let mut row = |field: &str, value: String| {
            out.push_str(&format!(
                "<tr><td>{}</td><td>{}</td></tr>\n",
                escape_html(field),
                escape_html(&value)
            ));
        };
        row("Schema version", BENCH_SCHEMA_VERSION.to_string());
        row("Fallback seed", self.seed.to_string());
        row("Runs per cell", self.runs.to_string());
        row(
            "Workload",
            self.workload
                .as_deref()
                .unwrap_or("default (every class, every tick)")
                .to_string(),
        );
        row("Fixtures", self.scenario_ids().len().to_string());
        row("Profiles", self.profile_ids().len().to_string());
        row("Modes", self.mode_names().len().to_string());
        row("Cells", self.cells.len().to_string());
        out.push_str("</table>\n");

        // The declared profile realizations, so the artifact states what
        // each symbolic profile was run as.
        if !self.profiles.is_empty() {
            out.push_str(
                "<table><caption>Impairment profile realizations</caption>\n\
                 <tr><th>Profile</th><th>Realization</th></tr>\n",
            );
            for (id, note) in &self.profiles {
                out.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td></tr>\n",
                    escape_html(id),
                    escape_html(note)
                ));
            }
            out.push_str("</table>\n");
        }

        // Grids: one per (metric, mode); fixtures as rows, profiles as
        // columns, the mean over runs as the value.
        let scenario_ids = self.scenario_ids();
        let profile_ids = self.profile_ids();
        let mode_names = self.mode_names();
        let panes = [
            ("Decisions per run, mean", "events:decision"),
            (
                "Health transitions per run, mean",
                "events:health_transition",
            ),
            ("Drops per run, mean", "events:packet_dropped_no_path"),
        ];
        for (caption, metric) in panes {
            for mode in &mode_names {
                out.push_str(&format!(
                    "<table><caption>{} &mdash; mode {}</caption>\n\
                     <tr><th>Fixture / Profile</th>",
                    escape_html(caption),
                    escape_html(mode)
                ));
                for profile in &profile_ids {
                    out.push_str(&format!("<th>{}</th>", escape_html(profile)));
                }
                out.push_str("</tr>\n");
                for scenario in &scenario_ids {
                    out.push_str(&format!("<tr><td>{}</td>", escape_html(scenario)));
                    for profile in &profile_ids {
                        let value = self
                            .cell_of(scenario, profile, mode)
                            .map(|cell| cell.stat_or_zero(metric, |m| m.mean))
                            .unwrap_or_else(|| "-".to_string());
                        out.push_str(&format!("<td>{}</td>", escape_html(&value)));
                    }
                    out.push_str("</tr>\n");
                }
                out.push_str("</table>\n");
            }
        }

        // One row per cell with the headline P50 statistics.
        if !self.cells.is_empty() {
            out.push_str(
                "<table><caption>Cells (P50 per metric)</caption>\n\
                 <tr><th>Cell</th><th>Fixture</th><th>Profile</th><th>Mode</th>\
                 <th>Seed</th><th>Runs</th><th>Events</th><th>Decisions</th>\
                 <th>Transitions</th><th>Drops</th></tr>\n",
            );
            for cell in &self.cells {
                out.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td>\
                     <td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                    escape_html(&cell.id),
                    escape_html(&cell.fixture),
                    escape_html(&cell.profile_id),
                    escape_html(cell.mode),
                    cell.seed,
                    cell.runs,
                    escape_html(&cell.stat_or_zero("event_count", |m| m.p50)),
                    escape_html(&cell.stat_or_zero("events:decision", |m| m.p50)),
                    escape_html(&cell.stat_or_zero("events:health_transition", |m| m.p50)),
                    escape_html(&cell.stat_or_zero("events:packet_dropped_no_path", |m| m.p50)),
                ));
            }
            out.push_str("</table>\n");
        }

        out.push_str("</body>\n</html>\n");
        out
    }
}

/// Runs one cell `runs` times and aggregates the run summaries. With
/// `workload` set, every run generates its stream from the spec,
/// seeded with the run's own seed, and folds it over the run's events
/// (see [`cell_events`]).
///
/// # Panics
///
/// Panics when `runs` is zero: there is nothing to aggregate.
pub fn run_cell(
    cell: &MatrixCell<'_>,
    fallback_seed: u64,
    runs: usize,
    workload: Option<&WorkloadSpec>,
) -> BenchCell {
    assert!(runs > 0, "a cell needs at least one run to aggregate");
    let scenario = &cell.scenario.scenario;
    let base_seed = scenario.seed.unwrap_or(fallback_seed);
    let mut summaries: Vec<Summary> = Vec::with_capacity(runs);
    for run_index in 0..runs {
        let seed = run_seed(base_seed, run_index);
        let mask = workload.map(|spec| {
            let stream = spec.stream(seed, SIM_DURATION_MS);
            stream.mask(SIM_TICK_MS, SIM_DURATION_MS)
        });
        let config = cell_config(scenario, cell.profile, cell.mode, seed);
        let report = run_mode_simulation(&config);
        let events = cell_events(
            &cell.id(),
            &cell.profile.id,
            cell.mode,
            seed,
            scenario,
            &report,
            mask.as_ref(),
        );
        summaries.push(summarize_events(&events));
    }
    BenchCell {
        id: cell.id(),
        scenario_id: scenario.scenario_id.clone(),
        fixture: cell.scenario.fixture.clone(),
        profile_id: cell.profile.id.clone(),
        mode: cell.mode.as_str(),
        seed: base_seed,
        runs,
        stats: aggregate(&summaries),
    }
}

/// Runs every cell of the matrix, in enumeration order. With `workload`
/// set, every cell runs the workload instead of the default pattern and
/// the report names it.
///
/// # Panics
///
/// Panics when `runs` is zero.
pub fn run_matrix(
    matrix: &Matrix,
    fallback_seed: u64,
    runs: usize,
    workload: Option<&WorkloadSpec>,
) -> BenchReport {
    BenchReport {
        seed: fallback_seed,
        runs,
        workload: workload.map(|spec| spec.id.clone()),
        profiles: matrix
            .profiles
            .iter()
            .map(|profile| (profile.id.clone(), profile.note.clone()))
            .collect(),
        cells: matrix
            .cells()
            .iter()
            .map(|cell| run_cell(cell, fallback_seed, runs, workload))
            .collect(),
    }
}

/// Writes `bench.json` (one compact JSON line plus a newline) and
/// `bench.html` into `out_dir`, creating it when missing. Returns the
/// two artifact paths.
pub fn write_bench_report(
    report: &BenchReport,
    out_dir: &Path,
) -> Result<(PathBuf, PathBuf), BenchError> {
    std::fs::create_dir_all(out_dir)
        .map_err(|e| BenchError::Io(format!("{}: {e}", out_dir.display())))?;
    let json_path = out_dir.join("bench.json");
    let mut text = report.to_json_string();
    text.push('\n');
    std::fs::write(&json_path, text)
        .map_err(|e| BenchError::Io(format!("{}: {e}", json_path.display())))?;
    let html_path = out_dir.join("bench.html");
    std::fs::write(&html_path, report.to_html())
        .map_err(|e| BenchError::Io(format!("{}: {e}", html_path.display())))?;
    Ok((json_path, html_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::scenarios_dir;
    use crate::matrix::profiles_path;
    use nearrtc_core::{PathId, TrafficClass};

    fn load_matrix() -> Matrix {
        Matrix::load(&scenarios_dir(), &profiles_path())
            .unwrap_or_else(|e| panic!("checked-in matrix should load: {e}"))
    }

    fn first_cell(matrix: &Matrix) -> MatrixCell<'_> {
        matrix.cells()[0].clone()
    }

    #[test]
    fn a_cell_run_aggregates_its_summaries() {
        let matrix = load_matrix();
        let cell = first_cell(&matrix);
        let bench_cell = run_cell(&cell, crate::SIM_DEFAULT_SEED, 3, None);
        assert_eq!(bench_cell.id, "M01-N00-active_standby");
        assert_eq!(bench_cell.scenario_id, "M01");
        assert_eq!(bench_cell.fixture, "relay-1.json");
        assert_eq!(bench_cell.profile_id, "N00");
        assert_eq!(bench_cell.mode, "active_standby");
        assert_eq!(bench_cell.seed, 4201, "fixture seed, not the fallback");
        assert_eq!(bench_cell.runs, 3);
        let event_count = bench_cell
            .metric("event_count")
            .expect("event_count metric");
        assert_eq!(event_count.n, 3, "every run contributed");
        assert!(event_count.min > 0.0, "the run has events");
        let decisions = bench_cell
            .metric("events:decision")
            .expect("an M01 run decides");
        assert!(decisions.mean > 0.0);
        // Every statistic is a plain non-negative number.
        for metric in &bench_cell.stats.metrics {
            assert!(metric.min >= 0.0, "{}", metric.name);
            assert!(metric.max >= metric.min, "{}", metric.name);
        }
    }

    #[test]
    fn run_seeds_advance_from_the_base_seed() {
        assert_eq!(run_seed(4204, 0), 4204);
        assert_eq!(run_seed(4204, 1), 4205);
        assert_eq!(run_seed(u64::MAX, 1), 0, "wrapping stays deterministic");
    }

    #[test]
    fn identical_inputs_give_identical_cells() {
        let matrix = load_matrix();
        let cell = matrix.cells()[27].clone(); // M02-N01-active_standby
        let a = run_cell(&cell, 7, 2, None);
        let b = run_cell(&cell, 7, 2, None);
        assert_eq!(a.stats, b.stats);
        assert_eq!(a.to_json_string(), b.to_json_string());
    }

    #[test]
    fn every_checked_in_fixture_carries_its_own_seed() {
        // All ten fixtures name a seed, so the fallback seed never
        // reaches a cell of the checked-in matrix.
        let matrix = load_matrix();
        let report = run_matrix(&matrix, 99, 1, None);
        assert!(report.cells.iter().all(|cell| cell.seed != 99));
        let seeds: Vec<u64> = report
            .cells
            .iter()
            .filter(|cell| cell.scenario_id == "M01")
            .map(|cell| cell.seed)
            .collect();
        assert_eq!(
            seeds,
            vec![4201; 24],
            "every cell of a fixture shares its seed"
        );
    }

    #[test]
    fn profile_governs_network_and_fixture_rate_survives() {
        let matrix = load_matrix();
        let m08 = &matrix.scenarios[7].scenario; // heterogeneous, fully measured
        let m05 = &matrix.scenarios[4].scenario; // relays 9 and 10 unmeasured
        let n03 = &matrix.profiles[3];
        let measured = &m08.relays[0];
        assert!(measured.estimated_rate_bps.is_some());
        let schedule = impairment_profile_for_path(m08, measured, n03);
        assert_eq!(
            schedule.initial.delay_ms, 200,
            "the profile's delay governs every path"
        );
        assert_eq!(
            schedule.initial.loss_ppm, 150_000,
            "the profile's loss governs every path"
        );
        assert_eq!(
            schedule.initial.rate_cap_bps,
            measured.estimated_rate_bps.unwrap(),
            "a measured rate is kept"
        );
        let unmeasured = &m05
            .relays
            .iter()
            .find(|relay| relay.estimated_rate_bps.is_none())
            .expect("an unmeasured relay for the substitution check");
        let schedule = impairment_profile_for_path(m05, unmeasured, n03);
        assert_eq!(
            schedule.initial.rate_cap_bps, 8_000_000,
            "an unmeasured path takes the profile rate"
        );
    }

    #[test]
    fn fixture_windows_become_impairment_steps() {
        let matrix = load_matrix();
        let m06 = &matrix.scenarios[5].scenario; // Direct recovers, window 0..4000
        let n03 = &matrix.profiles[3];
        let direct = m08_direct_or(m06);
        let schedule = impairment_profile_for_path(m06, direct, n03);
        assert_eq!(
            schedule.initial.loss_ppm, FAILED_SAMPLE_LOSS_PPM,
            "the window covers t=0, so the run starts failed"
        );
        let end = schedule
            .steps
            .iter()
            .find(|step| step.at_ms == 4_000)
            .expect("the window end is a change point");
        assert_eq!(end.params.loss_ppm, 150_000, "N03 loss resumes");
        assert_eq!(end.params.delay_ms, 200);
    }

    #[test]
    fn overlapping_window_and_step_keep_the_window_dominant() {
        // M07's Direct flaps in three windows; the third overlaps the N05
        // step at 10000ms. Inside a window the loss stays at the
        // failed-sample constant, whatever the profile step does.
        let matrix = load_matrix();
        let m07 = &matrix.scenarios[6].scenario;
        let n05 = &matrix.profiles[5];
        let direct = m08_direct_or(m07);
        let schedule = impairment_profile_for_path(m07, direct, n05);
        let loss_at = |now_ms: u64| {
            let mut params = schedule.initial;
            for step in &schedule.steps {
                if step.at_ms <= now_ms {
                    params = step.params;
                }
            }
            params
        };
        assert_eq!(loss_at(0).loss_ppm, 0, "no window at t=0");
        assert_eq!(
            loss_at(3_500).loss_ppm,
            FAILED_SAMPLE_LOSS_PPM,
            "first flap window"
        );
        assert_eq!(loss_at(5_500).loss_ppm, 0, "between flaps");
        assert_eq!(
            loss_at(10_500).loss_ppm,
            FAILED_SAMPLE_LOSS_PPM,
            "the step tick sits inside the third window"
        );
        assert_eq!(
            loss_at(13_000).delay_ms,
            400,
            "after the window the second leg governs"
        );
        assert_eq!(loss_at(16_000).loss_ppm, FAILED_SAMPLE_LOSS_PPM);
        assert_eq!(loss_at(18_000).loss_ppm, 200_000);
    }

    fn m08_direct_or(scenario: &Scenario) -> &PathMetrics {
        scenario
            .direct
            .as_ref()
            .expect("the scenario keeps its Direct path")
    }

    #[test]
    fn cell_config_wires_mode_seed_and_health() {
        let matrix = load_matrix();
        let scenario = &matrix.scenarios[3].scenario; // M04
        let profile = &matrix.profiles[3]; // N03
        let config = cell_config(scenario, profile, SchedulingMode::Striping, 99);
        assert_eq!(config.mode, SchedulingMode::Striping);
        assert_eq!(config.sim.seed, 99);
        assert_eq!(config.sim.duration_ms, SIM_DURATION_MS);
        assert_eq!(config.sim.tick_ms, SIM_TICK_MS);
        assert_eq!(config.sim.health, HealthConfig::default());
        assert_eq!(config.sim.paths.len(), scenario.paths().len());
        assert_eq!(config.impairments.len(), scenario.paths().len());
        assert_eq!(config.impairments[0].path_id, PathId(0));
        assert_eq!(
            config.sim.paths[0].rtt_p95_ms, 200,
            "SimPath mirrors the profile delay"
        );
        for path in &config.sim.paths {
            assert_eq!(path.fail_from_ms, None, "windows live on the schedule");
        }
    }

    #[test]
    fn cell_events_are_a_well_formed_stream() {
        let matrix = load_matrix();
        let cell = matrix.cells()[4].clone(); // M01-N01-striping
        let scenario = &cell.scenario.scenario;
        let config = cell_config(scenario, cell.profile, cell.mode, 4201);
        let report = run_mode_simulation(&config);
        let events = cell_events(
            &cell.id(),
            &cell.profile.id,
            cell.mode,
            4201,
            scenario,
            &report,
            None,
        );
        assert_eq!(events.first().unwrap().kind, EventKind::RunStart);
        assert_eq!(events.last().unwrap().kind, EventKind::RunEnd);
        let mut last_seq = None;
        let mut last_t_ms = None;
        for event in &events {
            event.validate_usage().unwrap_or_else(|e| panic!("{e}"));
            assert!(last_seq.is_none_or(|prev| event.seq > prev), "seq grows");
            assert!(last_t_ms.is_none_or(|prev| event.t_ms >= prev), "t grows");
            last_seq = Some(event.seq);
            last_t_ms = Some(event.t_ms);
        }
        let detail = &events[0].detail.as_ref().unwrap();
        assert_eq!(
            detail.get("cell_id").unwrap().as_str(),
            Some("M01-N01-striping")
        );
        assert_eq!(detail.get("profile_id").unwrap().as_str(), Some("N01"));
        assert_eq!(detail.get("mode").unwrap().as_str(), Some("striping"));
        assert_eq!(detail.get("seed").unwrap().as_u64(), Some(4201));
        assert!(
            detail.get("workload").is_none(),
            "the default pattern names no workload"
        );
        // The mapped summary carries the run's decisions and transitions.
        let summary = summarize_events(&events);
        assert_eq!(summary.event_count, events.len() as u64);
        assert_eq!(summary.scenario_id.as_deref(), Some("M01"));
        assert!(summary
            .decisions_by_class
            .iter()
            .any(|(class, _)| *class == TrafficClass::Control));
    }

    /// The screen-scroll spec of the checked-in workloads file, as a
    /// spec, so the workload run uses the file's parameters.
    fn screen_scroll_spec() -> WorkloadSpec {
        let specs = crate::workload::load_workloads(&crate::workload::workloads_path())
            .unwrap_or_else(|e| panic!("checked-in workloads should load: {e}"));
        crate::workload::spec_by_id(&specs, "screen_scroll")
            .expect("the file names screen_scroll")
            .clone()
    }

    #[test]
    fn a_workload_run_uses_the_workload_pattern_instead_of_the_default() {
        let matrix = load_matrix();
        let cell = matrix.cells()[4].clone(); // M01-N01-striping
        let scenario = &cell.scenario.scenario;
        let spec = screen_scroll_spec();
        let seed = 4201;

        let config = cell_config(scenario, cell.profile, cell.mode, seed);
        let report = run_mode_simulation(&config);
        let stream = spec.stream(seed, SIM_DURATION_MS);
        let mask = stream.mask(SIM_TICK_MS, SIM_DURATION_MS);
        let events = cell_events(
            &cell.id(),
            &cell.profile.id,
            cell.mode,
            seed,
            scenario,
            &report,
            Some(&mask),
        );

        // A well-formed stream that names the workload in run_start.
        assert_eq!(events.first().unwrap().kind, EventKind::RunStart);
        assert_eq!(events.last().unwrap().kind, EventKind::RunEnd);
        let detail = events[0].detail.as_ref().unwrap();
        assert_eq!(
            detail.get("workload").unwrap().as_str(),
            Some("screen_scroll")
        );
        let mut last_seq = None;
        let mut last_t_ms = None;
        for event in &events {
            event.validate_usage().unwrap_or_else(|e| panic!("{e}"));
            assert!(last_seq.is_none_or(|prev| event.seq > prev), "seq grows");
            assert!(last_t_ms.is_none_or(|prev| event.t_ms >= prev), "t grows");
            last_seq = Some(event.seq);
            last_t_ms = Some(event.t_ms);
            // Every decision and drop traces to workload traffic at its
            // own tick and class, carrying the folded packet count.
            if matches!(
                event.kind,
                EventKind::Decision | EventKind::PacketDroppedNoPath
            ) {
                let class = event.traffic_class.expect("traffic class");
                let traffic = mask
                    .traffic_at(event.t_ms, class)
                    .unwrap_or_else(|| panic!("no workload traffic at {}", event.t_ms));
                let event_detail = event.detail.as_ref().expect("workload detail");
                assert_eq!(
                    event_detail.get("workload_packets").unwrap().as_u64(),
                    Some(traffic.packets)
                );
                assert_eq!(
                    event_detail.get("workload_bytes").unwrap().as_u64(),
                    Some(traffic.bytes)
                );
            }
        }
        // The workload is sparser than the default pattern, which emits
        // one packet per class per tick.
        let default = cell_events(
            &cell.id(),
            &cell.profile.id,
            cell.mode,
            seed,
            scenario,
            &report,
            None,
        );
        let workload_decisions = events
            .iter()
            .filter(|e| e.kind == EventKind::Decision)
            .count();
        let default_decisions = default
            .iter()
            .filter(|e| e.kind == EventKind::Decision)
            .count();
        assert!(
            workload_decisions < default_decisions,
            "screen_scroll ({workload_decisions}) must decide less often than \
             the default pattern ({default_decisions})"
        );
        assert!(workload_decisions > 0, "the bursts do decide");
        // Deterministic: the same seed and spec replay identically.
        let again = run_cell(&cell, seed, 1, Some(&spec));
        let first = run_cell(&cell, seed, 1, Some(&spec));
        assert_eq!(first.stats, again.stats);
    }

    #[test]
    fn the_report_names_the_workload_it_ran() {
        let matrix = load_matrix();
        let spec = screen_scroll_spec();
        let without = run_matrix(&matrix, 7, 1, None);
        assert_eq!(without.workload, None);
        assert!(
            without.to_json_string().contains(r#""workload":null"#),
            "{}",
            &without.to_json_string()[..120]
        );
        assert!(without
            .to_html()
            .contains("default (every class, every tick)"));
        let with = run_matrix(&matrix, 7, 1, Some(&spec));
        assert_eq!(with.workload.as_deref(), Some("screen_scroll"));
        assert!(with
            .to_json_string()
            .contains(r#""workload":"screen_scroll""#));
        assert!(with.to_html().contains("Workload"));
    }

    #[test]
    fn the_full_matrix_runs_and_is_deterministic() {
        let matrix = load_matrix();
        let first = run_matrix(&matrix, crate::SIM_DEFAULT_SEED, 1, None);
        assert_eq!(first.cells.len(), 240);
        assert_eq!(first.runs, 1);
        assert_eq!(first.profiles.len(), 8);
        assert!(first.cells.iter().all(|cell| cell.runs == 1));
        assert!(first
            .cells
            .iter()
            .all(|cell| !cell.stats.metrics.is_empty()));
        let second = run_matrix(&matrix, crate::SIM_DEFAULT_SEED, 1, None);
        assert_eq!(first.to_json_string(), second.to_json_string());
        assert_eq!(first.to_html(), second.to_html());
    }

    #[test]
    fn bench_json_has_a_fixed_shape_and_round_trips_through_the_parser() {
        let matrix = load_matrix();
        let report = run_matrix(&matrix, 7, 1, None);
        let text = report.to_json_string();
        assert!(text
            .starts_with(r#"{"schema_version":1,"seed":7,"runs":1,"workload":null,"profiles":"#));
        let value = crate::json::parse(&text).unwrap();
        assert_eq!(value, report.to_json());
        let cell = &report.cells[15];
        let cell_text = cell.to_json_string();
        for key in [
            "id",
            "scenario_id",
            "fixture",
            "profile_id",
            "mode",
            "seed",
            "runs",
            "stats",
        ] {
            assert!(
                cell_text.contains(&format!("\"{key}\":")),
                "cell json lacks {key}: {cell_text:?}"
            );
        }
    }

    #[test]
    fn bench_html_has_tables_only_and_no_external_assets() {
        let matrix = load_matrix();
        let report = run_matrix(&matrix, 7, 1, None);
        let html = report.to_html();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<table>"));
        assert!(html.contains("<caption>"));
        assert!(html.contains("M04-N03-striping"), "cells are listed");
        assert!(html.contains("mode striping"), "one grid per mode");
        assert!(html.ends_with("</html>\n"));
        for banned in [
            "<script",
            "javascript:",
            "src=",
            "<img",
            "<link",
            "http://",
            "https://",
        ] {
            assert!(
                !html.contains(banned),
                "bench page must not contain {banned:?}"
            );
        }
    }

    #[test]
    fn missing_metrics_render_as_zero_in_html() {
        // A stream that never drops a packet has no drop metric; the
        // tables show the factual 0 rather than a gap.
        let matrix = load_matrix();
        let report = run_matrix(&matrix, 7, 1, None);
        for cell in &report.cells {
            if cell.metric("events:packet_dropped_no_path").is_none() {
                let html = cell.stat_or_zero("events:packet_dropped_no_path", |m| m.p50);
                assert_eq!(html, "0");
                return;
            }
        }
        panic!("expected at least one cell without drops");
    }

    #[test]
    fn bench_files_land_in_a_temp_dir() {
        let matrix = load_matrix();
        let report = run_matrix(&matrix, 3, 1, None);
        let dir = crate::tests::temp_dir("bench");
        let (json_path, html_path) = write_bench_report(&report, &dir).unwrap();
        assert_eq!(json_path, dir.join("bench.json"));
        assert_eq!(html_path, dir.join("bench.html"));
        let json = std::fs::read_to_string(&json_path).unwrap();
        assert!(json.ends_with('\n'));
        assert_eq!(json.trim_end(), report.to_json_string());
        let html = std::fs::read_to_string(&html_path).unwrap();
        assert_eq!(html, report.to_html());
        assert!(!json.is_empty() && !html.is_empty());
        // Writing the same report twice writes the same bytes.
        let (json_path_2, _) = write_bench_report(&report, &dir).unwrap();
        assert_eq!(
            std::fs::read(&json_path).unwrap(),
            std::fs::read(json_path_2).unwrap()
        );
        crate::tests::remove_dir(&dir);
    }

    #[test]
    fn a_cell_of_the_matrix_matches_a_direct_run_cell() {
        // run_matrix is run_cell over every cell, nothing more.
        let matrix = load_matrix();
        let cell = matrix.cells()[120].clone(); // M05-N05-striping
        let direct = run_cell(&cell, 5, 2, None);
        let report = run_matrix(&matrix, 5, 2, None);
        let listed = report
            .cells
            .iter()
            .find(|c| c.id == direct.id)
            .expect("cell in matrix report");
        assert_eq!(listed.stats, direct.stats);
    }

    #[test]
    #[should_panic(expected = "at least one run")]
    fn zero_runs_is_refused() {
        let matrix = load_matrix();
        run_cell(&first_cell(&matrix), 1, 0, None);
    }
}
