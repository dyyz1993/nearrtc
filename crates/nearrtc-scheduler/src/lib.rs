#![forbid(unsafe_code)]

//! NearRTC scheduler: path health tracking, direct-first policy,
//! shared-bottleneck capacity accounting and a deterministic simulator. Zero
//! external dependencies; all randomness comes from an internal `SplitMix64`
//! and all time is an explicit millisecond counter, never a wall clock.

mod bottleneck;
mod health;
mod policy;
mod sim;

pub use bottleneck::{
    bottleneck_report, session_bottleneck_report, BottleneckGroup, BottleneckReport,
};
pub use health::{HealthConfig, HealthTracker, HealthTransition, PathHealth, ReasonCode};
pub use policy::{DirectFirstPolicy, ScheduleDecision};
pub use sim::{run_simulation, SimConfig, SimEvent, SimEventKind, SimPath, SimReport, SplitMix64};

use nearrtc_core::{PathMetrics, TrafficClass};

/// Conservative baseline: healthy Direct first; otherwise healthy Relay with
/// lowest measured P95 RTT. No striping or bandwidth aggregation yet.
///
/// Thin wrapper over [`DirectFirstPolicy`] with no tracked history, kept for
/// callers that only have a snapshot of [`PathMetrics`].
pub fn direct_first_baseline(
    paths: &[PathMetrics],
    traffic: TrafficClass,
) -> Option<ScheduleDecision> {
    DirectFirstPolicy.select(
        paths,
        traffic,
        &HealthTracker::new(HealthConfig::default()),
        0,
    )
}
