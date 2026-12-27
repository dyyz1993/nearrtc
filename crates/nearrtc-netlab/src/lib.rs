#![forbid(unsafe_code)]

//! Network-lab support: scenario fixtures, run manifests and the JSONL
//! event stream a lab run produces.
//!
//! - [`fixtures`]: load and validate `network-lab/scenarios/*.json`
//!   into [`nearrtc_core`] path sets.
//! - [`manifest`]: the per-run `manifest.json` build and config record.
//! - [`events`]: the deterministic `events.jsonl` event stream, read and
//!   written.
//! - [`run`]: the pipeline from one fixture run to `manifest.json` and
//!   `events.jsonl`, driven by the scheduler simulator.
//! - [`report`]: the `summary.json` counts and static `report.html`,
//!   built from `events.jsonl` alone.
//! - [`replay`]: a written `events.jsonl` read back and validated as
//!   events, with filters by kind and path.
//! - [`stats`]: repeated-run statistics over N summaries of the same
//!   scenario: per-metric median, P50, P95, min, max and a confidence
//!   interval, computed deterministically.
//! - [`matrix`]: the benchmark matrix — fixtures M01-M10 crossed with
//!   the N00-N07 impairment profiles and the three scheduler modes,
//!   240 cells with stable ids like `M04-N03-striping`.
//! - [`bench`]: the matrix runner — every cell through the simulator,
//!   per-run event summaries aggregated with [`stats`], written as
//!   `bench.json` and a tables-only `bench.html`.
//! - [`workload`]: the deterministic traffic generators a matrix run
//!   can use instead of the default pattern — constant rate,
//!   variable bitrate, screen scroll and a single idle-to-burst
//!   transition — seeded over the simulator clock, with the
//!   `network-lab/scenarios/workloads.json` parameters.
//! - [`deadline`]: deadline-aware retransmission over the reliability
//!   layer of `nearrtc_core`: retransmit while a resend can still
//!   arrive in time, abandon (and count) everything else.
//! - [`udp_path`]: a localhost UDP packet path that sequences, reorders
//!   and retransmits real datagrams through the reliability layer.
//! - [`probe_path`]: a real loopback UDP probe/echo path driven by the
//!   deterministic probe scheduler and estimator of `nearrtc-scheduler`,
//!   with a CLI (`neartc-probe`); [`probe_path::run_probe_pair`] probes a
//!   Direct and a Relay endpoint at once and reports the health
//!   transitions and per-class migrations the direct-first policy
//!   produces, the live counterpart of the simulator's migration list
//!   (CLI: `neartc-migrate`).
//! - [`json`]: the minimal strict JSON reader/writer they all share.

pub mod bench;
pub mod deadline;
pub mod events;
pub mod fixtures;
pub mod json;
pub mod manifest;
pub mod matrix;
pub mod probe_path;
pub mod replay;
pub mod report;
pub mod run;
pub mod stats;
pub mod udp_path;
pub mod workload;

pub use bench::{
    cell_config, cell_events, cell_params, impairment_profile_for_path, run_cell, run_matrix,
    run_seed, write_bench_report, BenchCell, BenchError, BenchReport, BENCH_SCHEMA_VERSION,
    FAILED_SAMPLE_LOSS_PPM,
};
pub use deadline::{AbandonReason, DeadlineRtx, RtxDecision};
pub use events::{
    class_from_str, class_str, direction_from_str, direction_str, Event, EventError, EventField,
    EventKind, JsonlReader, JsonlWriter, EVENT_SCHEMA_VERSION,
};
pub use fixtures::{
    load_relay_scenario, load_scenario_file, parse_scenario, relay_fixture_path,
    scenario_from_json, scenarios_dir, FixtureError, Scenario, FIXTURE_SCHEMA_VERSION,
};
pub use json::{Json, JsonError};
pub use manifest::{
    commit_sha, for_scenario, now_utc_rfc3339, rustc_version, target_triple, RunManifest,
    MANIFEST_SCHEMA_VERSION,
};
pub use matrix::{
    cell_id, mode_from_str, profiles_path, Matrix, MatrixCell, MatrixError, MatrixProfile,
    MatrixScenario, TransitionLeg, ASYMMETRIC_DELAY_MS, ASYMMETRIC_JITTER_MS, ASYMMETRIC_LOSS_PPM,
    ASYMMETRIC_RATE_BPS, BURST_BAD_LOSS_PPM, BURST_GOOD_LOSS_PPM, BURST_P_BAD_TO_GOOD_PPM,
    BURST_P_GOOD_TO_BAD_PPM, PROFILE_STEP_AT_MS, SCHEDULER_MODES,
};
pub use probe_path::{
    path_state_str, run_probe, run_probe_against, run_probe_pair, EchoServer, PairPathStats,
    PairProbeConfig, PairProbeReport, PathProber, ProbeImpairment, ProbeRunConfig, ProbeRunReport,
    MIGRATE_DIRECT_PATH, MIGRATE_RELAY_PATH, PROBE_PATH,
};
pub use replay::{Replay, ReplayError};
pub use report::{
    escape_html, summarize_events, summarize_jsonl, Summary, SummaryError, SUMMARY_SCHEMA_VERSION,
};
pub use run::{
    read_events_file, run_fixture, run_pipeline, run_pipeline_with, write_events,
    write_events_file, write_manifest_file, FixtureRun, RunError, SESSION_ID,
    SIM_DEFAULT_JITTER_MS, SIM_DEFAULT_LOSS_PPM, SIM_DEFAULT_RTT_P95_MS, SIM_DEFAULT_SEED,
    SIM_DURATION_MS, SIM_TICK_MS,
};
pub use stats::{
    aggregate, confidence_interval, format_stat, metric_stats, metric_values, percentile,
    summaries_from_dir, MetricStats, StatsError, StatsReport, STATS_SCHEMA_VERSION, Z_95,
};
pub use udp_path::{run_localhost, Datagram, UdpPathReport, FLAG_PROBE, FLAG_RETRANSMIT};
pub use workload::{
    load_workloads, spec_by_id, workloads_path, ConstantRate, IdleToBurst, ScreenScroll,
    TickTraffic, VariableBitrate, WorkloadError, WorkloadGenerator, WorkloadMask, WorkloadPacket,
    WorkloadSpec, WorkloadStream, WORKLOAD_GENERATORS, WORKLOAD_SCHEMA_VERSION,
};

#[cfg(test)]
pub(crate) mod tests {
    /// A fresh temp directory for one test; tests never touch sockets, so
    /// the filesystem is the only shared resource they need.
    pub fn temp_dir(tag: &str) -> std::path::PathBuf {
        use core::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nearrtc-netlab-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Best-effort cleanup of a [`temp_dir`].
    pub fn remove_dir(dir: &std::path::Path) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub struct NetworkProfile {
    pub name: &'static str,
    pub rtt_ms: u32,
    pub jitter_ms: u32,
    pub loss_percent: f32,
    pub rate_mbps: u32,
}
pub const PROFILES: &[NetworkProfile] = &[
    NetworkProfile {
        name: "N00-clean",
        rtt_ms: 20,
        jitter_ms: 0,
        loss_percent: 0.0,
        rate_mbps: 100,
    },
    NetworkProfile {
        name: "N01-ordinary",
        rtt_ms: 50,
        jitter_ms: 10,
        loss_percent: 1.0,
        rate_mbps: 35,
    },
    NetworkProfile {
        name: "N02-moderate",
        rtt_ms: 100,
        jitter_ms: 20,
        loss_percent: 5.0,
        rate_mbps: 35,
    },
    NetworkProfile {
        name: "N03-severe",
        rtt_ms: 200,
        jitter_ms: 50,
        loss_percent: 15.0,
        rate_mbps: 8,
    },
    NetworkProfile {
        name: "N04-extreme",
        rtt_ms: 400,
        jitter_ms: 100,
        loss_percent: 20.0,
        rate_mbps: 8,
    },
];
