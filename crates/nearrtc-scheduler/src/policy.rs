//! Direct-first scheduling policy.
//!
//! Candidates are ranked deterministically (P95 RTT, then [`PathId`]) and
//! filtered through [`HealthTracker::usable`], so failed, draining, probing,
//! stale and disabled paths never carry new traffic. Replicas stay empty in
//! this slice; no striping or duplication is done yet.

use crate::health::{HealthTracker, ReasonCode};
use nearrtc_core::{PathId, PathKind, PathMetrics, PathState, TrafficClass};

/// One scheduling outcome: a primary path, optional replicas and the reason.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleDecision {
    pub primary: PathId,
    pub replicas: Vec<PathId>,
    pub reason: ReasonCode,
}

/// Conservative baseline policy: healthy Direct first, healthy Relay as
/// fallback, degraded paths only as last resort. Tolerant classes
/// ([`TrafficClass::Bulk`], [`TrafficClass::VideoDelta`]) prefer a degraded
/// Direct over a healthy Relay to keep the direct path warm; realtime classes
/// avoid degradation until nothing usable remains.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DirectFirstPolicy;

impl DirectFirstPolicy {
    /// Picks a primary path. Returns `None` only when every path is unusable.
    pub fn select(
        &self,
        paths: &[PathMetrics],
        traffic: TrafficClass,
        health: &HealthTracker,
        now_ms: u64,
    ) -> Option<ScheduleDecision> {
        // Rank by (P95 RTT, id): missing measurements sort last, ties break
        // on the stable path id so input order never changes the result.
        let mut candidates: Vec<&PathMetrics> =
            paths.iter().filter(|p| health.usable(p, now_ms)).collect();
        candidates.sort_by_key(|p| (p.rtt_p95_ms.unwrap_or(u32::MAX), p.id.0));

        let healthy_direct = || {
            candidates
                .iter()
                .find(|p| p.kind == PathKind::Direct && p.state == PathState::Healthy)
                .copied()
        };
        let healthy_relay = || {
            candidates
                .iter()
                .find(|p| p.kind == PathKind::Relay && p.state == PathState::Healthy)
                .copied()
        };
        let degraded_direct = || {
            candidates
                .iter()
                .find(|p| p.kind == PathKind::Direct && p.state == PathState::Degraded)
                .copied()
        };
        let degraded_relay = || {
            candidates
                .iter()
                .find(|p| p.kind == PathKind::Relay && p.state == PathState::Degraded)
                .copied()
        };

        let tolerant = matches!(traffic, TrafficClass::Bulk | TrafficClass::VideoDelta);
        let picked: Option<(&PathMetrics, ReasonCode)> = if let Some(p) = healthy_direct() {
            Some((p, ReasonCode::HealthyDirectPreferred))
        } else if let Some(p) = degraded_direct().filter(|_| tolerant) {
            Some((p, ReasonCode::DegradedDirectSelected))
        } else if let Some(p) = healthy_relay() {
            Some((p, ReasonCode::DirectUnavailableRelayFallback))
        } else if let Some(p) = degraded_direct() {
            Some((p, ReasonCode::DegradedDirectSelected))
        } else {
            degraded_relay().map(|p| (p, ReasonCode::DegradedRelaySelected))
        };

        picked.map(|(p, reason)| ScheduleDecision {
            primary: p.id,
            replicas: Vec::new(),
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::health::{HealthConfig, HealthTracker};

    use super::*;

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

    const CLASSES: [TrafficClass; 5] = [
        TrafficClass::Control,
        TrafficClass::Audio,
        TrafficClass::VideoKey,
        TrafficClass::VideoDelta,
        TrafficClass::Bulk,
    ];

    fn tracker() -> HealthTracker {
        HealthTracker::new(HealthConfig::default())
    }

    #[test]
    fn healthy_direct_beats_faster_relay() {
        let paths = vec![
            p(1, PathKind::Direct, PathState::Healthy, 40),
            p(2, PathKind::Relay, PathState::Healthy, 5),
        ];
        let d = DirectFirstPolicy
            .select(&paths, TrafficClass::Control, &tracker(), 0)
            .unwrap();
        assert_eq!(d.primary, PathId(1));
        assert_eq!(d.reason, ReasonCode::HealthyDirectPreferred);
        assert!(d.replicas.is_empty());
    }

    #[test]
    fn relay_fallback_when_direct_failed() {
        let paths = vec![
            p(1, PathKind::Direct, PathState::Failed, 20),
            p(2, PathKind::Relay, PathState::Healthy, 80),
        ];
        let d = DirectFirstPolicy
            .select(&paths, TrafficClass::Audio, &tracker(), 0)
            .unwrap();
        assert_eq!(d.primary, PathId(2));
        assert_eq!(d.reason, ReasonCode::DirectUnavailableRelayFallback);
    }

    #[test]
    fn none_when_no_usable_path() {
        let paths = vec![p(1, PathKind::Direct, PathState::Failed, 20)];
        assert!(DirectFirstPolicy
            .select(&paths, TrafficClass::Bulk, &tracker(), 0)
            .is_none());
    }

    #[test]
    fn failed_draining_probing_stale_paths_never_selected() {
        let mut paths = vec![
            p(1, PathKind::Direct, PathState::Failed, 1),
            p(2, PathKind::Direct, PathState::Healthy, 1),
            p(3, PathKind::Direct, PathState::Probing, 1),
            p(4, PathKind::Relay, PathState::Failed, 1),
            p(5, PathKind::Direct, PathState::Healthy, 1),
            p(6, PathKind::Relay, PathState::Healthy, 80),
        ];
        for m in &mut paths {
            m.sample_ts_ms = Some(6_000);
        }
        paths[4].sample_ts_ms = Some(0); // stale under default config at t=6s
        let mut tracker = tracker();
        tracker.register(PathId(2), PathKind::Direct);
        tracker.set_disabled(PathId(2), true);
        for class in CLASSES {
            let d = DirectFirstPolicy
                .select(&paths, class, &tracker, 6_000)
                .unwrap();
            assert_ne!(d.primary, PathId(1));
            assert_ne!(d.primary, PathId(2), "disabled path must not be selected");
            assert_ne!(d.primary, PathId(3));
            assert_ne!(d.primary, PathId(4));
            assert_ne!(d.primary, PathId(5), "stale path must not be selected");
            assert_eq!(d.primary, PathId(6));
            assert!(d.replicas.is_empty());
        }
    }

    #[test]
    fn tracker_failed_state_blocks_selection() {
        // Metrics claim healthy but the tracker already failed the path.
        let mut tracker = tracker();
        tracker.register(PathId(1), PathKind::Direct);
        tracker.observe(&p(1, PathKind::Direct, PathState::Failed, 20), 0);
        let paths = vec![
            p(1, PathKind::Direct, PathState::Healthy, 1),
            p(2, PathKind::Relay, PathState::Healthy, 90),
        ];
        for class in CLASSES {
            let d = DirectFirstPolicy
                .select(&paths, class, &tracker, 0)
                .unwrap();
            assert_eq!(
                d.primary,
                PathId(2),
                "{class:?} must skip tracker-failed path"
            );
        }
    }

    #[test]
    fn selection_is_order_independent() {
        let a = vec![
            p(1, PathKind::Relay, PathState::Healthy, 70),
            p(2, PathKind::Relay, PathState::Healthy, 70),
            p(3, PathKind::Direct, PathState::Healthy, 70),
        ];
        let b: Vec<PathMetrics> = a.iter().rev().cloned().collect();
        let tracker = tracker();
        for class in CLASSES {
            let da = DirectFirstPolicy.select(&a, class, &tracker, 0).unwrap();
            let db = DirectFirstPolicy.select(&b, class, &tracker, 0).unwrap();
            assert_eq!(da, db);
            assert_eq!(da.primary, PathId(3), "tie broken by lowest id");
        }
    }

    #[test]
    fn tolerant_classes_prefer_degraded_direct_over_healthy_relay() {
        let paths = vec![
            p(1, PathKind::Direct, PathState::Degraded, 40),
            p(2, PathKind::Relay, PathState::Healthy, 80),
        ];
        let tracker = tracker();
        for class in [TrafficClass::Bulk, TrafficClass::VideoDelta] {
            let d = DirectFirstPolicy
                .select(&paths, class, &tracker, 0)
                .unwrap();
            assert_eq!(d.primary, PathId(1));
            assert_eq!(d.reason, ReasonCode::DegradedDirectSelected);
        }
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
        ] {
            let d = DirectFirstPolicy
                .select(&paths, class, &tracker, 0)
                .unwrap();
            assert_eq!(d.primary, PathId(2));
            assert_eq!(d.reason, ReasonCode::DirectUnavailableRelayFallback);
        }
    }

    #[test]
    fn degraded_relay_is_last_resort() {
        let paths = vec![p(1, PathKind::Relay, PathState::Degraded, 40)];
        let d = DirectFirstPolicy
            .select(&paths, TrafficClass::Control, &tracker(), 0)
            .unwrap();
        assert_eq!(d.primary, PathId(1));
        assert_eq!(d.reason, ReasonCode::DegradedRelaySelected);
    }
}
