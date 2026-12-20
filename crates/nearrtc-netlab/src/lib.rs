#![forbid(unsafe_code)]

//! Network-lab support: scenario fixtures, run manifests and the JSONL
//! event stream a lab run produces.
//!
//! - [`fixtures`]: load and validate `network-lab/scenarios/*.json`
//!   into [`nearrtc_core`] path sets.
//! - [`manifest`]: the per-run `manifest.json` build and config record.
//! - [`events`]: the deterministic `events.jsonl` event stream.
//! - [`json`]: the minimal strict JSON reader/writer they all share.

pub mod events;
pub mod fixtures;
pub mod json;
pub mod manifest;

pub use events::{
    class_from_str, class_str, direction_from_str, direction_str, Event, EventError, EventField,
    EventKind, JsonlWriter, EVENT_SCHEMA_VERSION,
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
