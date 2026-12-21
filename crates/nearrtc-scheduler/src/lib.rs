#![forbid(unsafe_code)]

//! NearRTC scheduler: path health tracking, direct-first policy,
//! shared-bottleneck capacity accounting, a time-varying impairment model,
//! the three scheduling modes and a deterministic simulator. Zero external
//! dependencies; all randomness comes from an internal `SplitMix64` and all
//! time is an explicit millisecond counter, never a wall clock.

mod bottleneck;
mod health;
mod impair;
mod modes;
mod policy;
mod sim;

pub use bottleneck::{
    bottleneck_report, session_bottleneck_report, BottleneckGroup, BottleneckReport,
};
pub use health::{HealthConfig, HealthTracker, HealthTransition, PathHealth, ReasonCode};
pub use impair::{
    longest_loss_run, GilbertElliotConfig, ImpairmentModel, ImpairmentParams, ImpairmentProfile,
    ImpairmentSample, ImpairmentStep,
};
pub use modes::{ModeDecision, ModeScheduler, SchedulingMode};
pub use policy::{DirectFirstPolicy, ScheduleDecision};
pub use sim::{
    impairment_profile_for, run_mode_simulation, run_simulation, ModeSimConfig, ModeSimReport,
    PacketOutcome, SimConfig, SimEvent, SimEventKind, SimPacket, SimPath, SimReport, SplitMix64,
};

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
