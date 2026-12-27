#![forbid(unsafe_code)]

//! NearRTC scheduler: path health tracking, direct-first policy,
//! shared-bottleneck capacity accounting, a time-varying impairment model,
//! the three scheduling modes, a deterministic probe scheduler, traffic
//! class migration tracking and a deterministic simulator. Zero external
//! dependencies; all randomness comes from an internal `SplitMix64` and
//! all time is an explicit millisecond counter, never a wall clock.

mod adaptive;
mod bottleneck;
mod health;
mod impair;
mod migration;
mod modes;
mod policy;
mod probe;
mod sim;

pub use adaptive::*;
pub use bottleneck::{
    bottleneck_report, session_bottleneck_report, BottleneckGroup, BottleneckReport,
};
pub use health::{HealthConfig, HealthTracker, HealthTransition, PathHealth, ReasonCode};
pub use impair::{
    longest_loss_run, GilbertElliotConfig, ImpairmentModel, ImpairmentParams, ImpairmentProfile,
    ImpairmentSample, ImpairmentStep,
};
pub use migration::{Migration, MigrationTracker, TRAFFIC_CLASSES};
pub use modes::{ModeDecision, ModeScheduler, SchedulingMode};
pub use policy::{DirectFirstPolicy, ScheduleDecision};
pub use probe::{ProbeConfig, ProbeOutcome, ProbeScheduler, ProbeStats};
pub use sim::{
    impairment_profile_for, run_mode_simulation, run_simulation, ModeSimConfig, ModeSimReport,
    PacketOutcome, SimConfig, SimEvent, SimEventKind, SimPacket, SimPath, SimReport, SplitMix64,
};

use nearrtc_core::{PathMetrics, TrafficClass};

/// Combined Direct-first path choice and adaptive media decision.
#[derive(Clone, Debug)]
pub struct AdaptivePathPlan {
    pub schedule: ScheduleDecision,
    pub policy: PolicyDecision,
}

/// Combine the existing Direct/Relay path choice with the adaptive media
/// policy. The path selector remains Direct-first; the policy controls
/// bitrate, FEC, frame deadline behavior and quality adaptation.
pub fn plan_adaptive(
    paths: &[PathMetrics],
    traffic: TrafficClass,
    input: &PolicyInput,
) -> Option<AdaptivePathPlan> {
    let schedule = direct_first_baseline(paths, traffic)?;
    let policy = AdaptivePolicy::decide(input);
    Some(AdaptivePathPlan { schedule, policy })
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use nearrtc_core::{PathId, PathKind, PathState};

    fn p(id: u16, kind: PathKind, state: PathState, rtt: u32) -> PathMetrics {
        PathMetrics {
            id: PathId(id),
            kind,
            state,
            rtt_p50_ms: Some(rtt),
            rtt_p95_ms: Some(rtt + 5),
            jitter_p95_ms: Some(2),
            loss_ppm: Some(0),
            reorder_rate_ppm: None,
            estimated_rate_bps: Some(10_000_000),
            send_queue_bytes: 0,
            last_ack_age_ms: Some(10),
            shared_bottleneck_group: None,
            sample_ts_ms: Some(0),
            confidence: None,
        }
    }

    #[test]
    fn adaptive_plan_combines_path_and_media_policy() {
        let paths = vec![p(1, PathKind::Direct, PathState::Healthy, 200)];
        let plan =
            plan_adaptive(&paths, TrafficClass::VideoDelta, &PolicyInput::default()).unwrap();
        assert_eq!(plan.schedule.primary, PathId(1));
        assert!(plan.policy.zero_wait);
    }
}
