#![forbid(unsafe_code)]

mod adaptive;
pub use adaptive::*;

use nearrtc_core::{PathId, PathKind, PathMetrics, PathState, TrafficClass};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleDecision {
    pub primary: PathId,
    pub replicas: Vec<PathId>,
    pub reason: &'static str,
}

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
pub fn direct_first_baseline(paths: &[PathMetrics], _traffic: TrafficClass)
    -> Option<ScheduleDecision>
{
    let direct = paths.iter()
        .filter(|p| p.kind == PathKind::Direct && p.state == PathState::Healthy)
        .min_by_key(|p| p.rtt_p95_ms.unwrap_or(u32::MAX));
    let selected = direct.or_else(|| paths.iter()
        .filter(|p| p.kind == PathKind::Relay && p.state == PathState::Healthy)
        .min_by_key(|p| p.rtt_p95_ms.unwrap_or(u32::MAX)))?;

    Some(ScheduleDecision {
        primary: selected.id,
        replicas: vec![],
        reason: if selected.kind == PathKind::Direct {
            "healthy_direct_preferred"
        } else { "direct_unavailable_relay_fallback" },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(id: u16, kind: PathKind, state: PathState, rtt: u32) -> PathMetrics {
        PathMetrics {
            id: PathId(id), kind, state, rtt_p50_ms: Some(rtt),
            rtt_p95_ms: Some(rtt + 5), jitter_p95_ms: Some(2),
            loss_ppm: Some(0), estimated_rate_bps: Some(10_000_000),
            send_queue_bytes: 0, last_ack_age_ms: Some(10),
            shared_bottleneck_group: None,
        }
    }
    #[test]
    fn healthy_direct_beats_faster_relay() {
        let paths = vec![p(1, PathKind::Direct, PathState::Healthy, 40),
                         p(2, PathKind::Relay, PathState::Healthy, 5)];
        assert_eq!(direct_first_baseline(&paths, TrafficClass::Control).unwrap().primary, PathId(1));
    }
    #[test]
    fn relay_fallback_when_direct_failed() {
        let paths = vec![p(1, PathKind::Direct, PathState::Failed, 20),
                         p(2, PathKind::Relay, PathState::Healthy, 80)];
        assert_eq!(direct_first_baseline(&paths, TrafficClass::Audio).unwrap().primary, PathId(2));
    }
    #[test]
    fn none_when_no_healthy_path() {
        let paths = vec![p(1, PathKind::Direct, PathState::Failed, 20)];
        assert!(direct_first_baseline(&paths, TrafficClass::Bulk).is_none());
    }

    #[test]
    fn adaptive_plan_combines_path_and_media_policy() {
        let paths = vec![p(1, PathKind::Direct, PathState::Healthy, 200)];
        let plan = plan_adaptive(&paths, TrafficClass::VideoDelta, &PolicyInput::default()).unwrap();
        assert_eq!(plan.schedule.primary, PathId(1));
        assert!(plan.policy.zero_wait);
    }
}
