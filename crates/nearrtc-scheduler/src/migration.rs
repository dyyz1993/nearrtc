//! Traffic-class migration tracking over the direct-first policy.
//!
//! Failure *detection* lives in [`crate::health`]: probe loss and stale
//! samples fail a Direct path there, and the recovery hysteresis
//! ([`HealthConfig::direct_recovery_hysteresis_ms`]) decides when it may
//! come back. Failure *migration* is this module: it watches the primary
//! path [`DirectFirstPolicy`] picks for each traffic class and records one
//! [`Migration`] per class whenever that primary changes.
//!
//! The chain is therefore: probe loss or silence fails the Direct in the
//! [`HealthTracker`], the policy falls back to the Relay, and the tracker
//! here turns that decision change into a migration — one per traffic
//! class, because each class moves on its own decision. Traffic returns to
//! the Direct only when the policy picks it again, and the policy cannot
//! pick it before the [`HealthTracker`] has let it recover, which for a
//! Direct requires the hysteresis run of continuously good samples.
//!
//! Nothing here measures anything: [`MigrationTracker::observe`] folds one
//! already-made decision and keeps a small, fully ordered table of
//! `(class, primary)` pairs, so identical call sequences always produce
//! identical migration lists regardless of how many paths exist or what
//! order the classes were first assigned in.

use crate::health::{HealthTracker, ReasonCode};
use crate::policy::{DirectFirstPolicy, ScheduleDecision};
use nearrtc_core::{PathId, PathMetrics, TrafficClass};

/// The traffic classes, in schema order. Kept here so every migration list
/// comes out in the same order the event schema uses.
pub const TRAFFIC_CLASSES: [TrafficClass; 5] = [
    TrafficClass::Control,
    TrafficClass::Audio,
    TrafficClass::VideoKey,
    TrafficClass::VideoDelta,
    TrafficClass::Bulk,
];

/// One class-wide path change: the class stopped riding `from` and moved
/// to `to` at `at_ms`, because the policy decision changed. `reason` is the
/// reason of the *new* decision, so a Direct loss failover carries
/// [`ReasonCode::DirectUnavailableRelayFallback`] and a return to a
/// recovered Direct carries [`ReasonCode::HealthyDirectPreferred`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Migration {
    pub class: TrafficClass,
    /// Path the class rode until now.
    pub from: PathId,
    /// Path the class rides from now on.
    pub to: PathId,
    pub at_ms: u64,
    pub reason: ReasonCode,
}

/// Tracks the primary path each class rides and turns decision changes
/// into [`Migration`]s.
///
/// The first assignment of a class is not a migration: a class that had no
/// primary before cannot migrate away from one. Every later change of the
/// primary produces exactly one [`Migration`]. The table is kept in
/// ascending [`TrafficClass::priority`] order, so `assignments()` reads the
/// same no matter in which order classes were first observed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigrationTracker {
    assigned: Vec<(TrafficClass, PathId)>,
}

impl Default for MigrationTracker {
    fn default() -> Self {
        MigrationTracker::new()
    }
}

impl MigrationTracker {
    pub fn new() -> Self {
        MigrationTracker {
            assigned: Vec::new(),
        }
    }

    /// The `(class, primary)` pairs, ascending by
    /// [`TrafficClass::priority`]. Classes never assigned are absent, not
    /// `null`.
    pub fn assignments(&self) -> &[(TrafficClass, PathId)] {
        &self.assigned
    }

    /// The primary one class currently rides, if it was ever assigned.
    pub fn primary(&self, class: TrafficClass) -> Option<PathId> {
        self.assigned
            .iter()
            .find(|(c, _)| *c == class)
            .map(|(_, id)| *id)
    }

    /// Folds one policy decision for `class`. Returns the migration that
    /// happened when the primary changed, or `None` on a first assignment
    /// or an unchanged primary.
    pub fn observe(
        &mut self,
        class: TrafficClass,
        decision: &ScheduleDecision,
        now_ms: u64,
    ) -> Option<Migration> {
        let position = self.assigned.iter().position(|(c, _)| *c == class);
        let Some(index) = position else {
            // First assignment: nothing to migrate away from. Keep the
            // table sorted by class priority.
            let priority = class.priority();
            let index = self
                .assigned
                .iter()
                .position(|(c, _)| c.priority() > priority)
                .unwrap_or(self.assigned.len());
            self.assigned.insert(index, (class, decision.primary));
            return None;
        };
        let previous = self.assigned[index].1;
        if previous == decision.primary {
            return None;
        }
        self.assigned[index].1 = decision.primary;
        Some(Migration {
            class,
            from: previous,
            to: decision.primary,
            at_ms: now_ms,
            reason: decision.reason,
        })
    }

    /// Convenience for callers that only have a snapshot: runs
    /// [`DirectFirstPolicy::select`] for every class in schema order and
    /// folds each decision, returning the migrations it produced in schema
    /// class order.
    pub fn observe_snapshot(
        &mut self,
        paths: &[PathMetrics],
        policy: DirectFirstPolicy,
        health: &HealthTracker,
        now_ms: u64,
    ) -> Vec<Migration> {
        TRAFFIC_CLASSES
            .iter()
            .filter_map(|class| {
                policy
                    .select(paths, *class, health, now_ms)
                    .and_then(|decision| self.observe(*class, &decision, now_ms))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::{HealthConfig, ReasonCode as Reason};
    use nearrtc_core::{PathKind, PathState};

    fn metrics(id: u16, kind: PathKind, state: PathState, now: u64) -> PathMetrics {
        PathMetrics {
            id: PathId(id),
            kind,
            state,
            rtt_p50_ms: Some(20),
            rtt_p95_ms: Some(40),
            jitter_p95_ms: Some(2),
            loss_ppm: Some(0),
            reorder_rate_ppm: None,
            estimated_rate_bps: Some(10_000_000),
            send_queue_bytes: 0,
            last_ack_age_ms: Some(10),
            shared_bottleneck_group: None,
            sample_ts_ms: Some(now),
            confidence: None,
        }
    }

    fn decision(primary: u16, reason: Reason) -> ScheduleDecision {
        ScheduleDecision {
            primary: PathId(primary),
            replicas: Vec::new(),
            reason,
        }
    }

    #[test]
    fn first_assignment_is_not_a_migration() {
        let mut tracker = MigrationTracker::new();
        assert!(tracker
            .observe(
                TrafficClass::Audio,
                &decision(2, Reason::DirectUnavailableRelayFallback),
                100
            )
            .is_none());
        assert_eq!(tracker.primary(TrafficClass::Audio), Some(PathId(2)));
        assert_eq!(tracker.primary(TrafficClass::Bulk), None);
    }

    #[test]
    fn a_changed_primary_is_exactly_one_migration() {
        let mut tracker = MigrationTracker::new();
        tracker.observe(
            TrafficClass::Audio,
            &decision(1, Reason::HealthyDirectPreferred),
            0,
        );
        assert_eq!(
            tracker.observe(
                TrafficClass::Audio,
                &decision(1, Reason::HealthyDirectPreferred),
                200
            ),
            None,
            "unchanged primary produces nothing"
        );
        let migration = tracker
            .observe(
                TrafficClass::Audio,
                &decision(2, Reason::DirectUnavailableRelayFallback),
                400,
            )
            .expect("a changed primary migrates");
        assert_eq!(migration.class, TrafficClass::Audio);
        assert_eq!(migration.from, PathId(1));
        assert_eq!(migration.to, PathId(2));
        assert_eq!(migration.at_ms, 400);
        assert_eq!(
            migration.reason,
            Reason::DirectUnavailableRelayFallback,
            "the reason is the new decision's reason"
        );
        assert_eq!(tracker.primary(TrafficClass::Audio), Some(PathId(2)));
        assert_eq!(
            tracker.observe(
                TrafficClass::Audio,
                &decision(2, Reason::DirectUnavailableRelayFallback),
                600
            ),
            None
        );
    }

    #[test]
    fn assignments_are_ordered_by_class_priority_regardless_of_observation_order() {
        let reversed = [
            TrafficClass::Bulk,
            TrafficClass::VideoDelta,
            TrafficClass::VideoKey,
            TrafficClass::Audio,
            TrafficClass::Control,
        ];
        let mut tracker = MigrationTracker::new();
        for class in TRAFFIC_CLASSES.iter().rev() {
            tracker.observe(*class, &decision(1, Reason::HealthyDirectPreferred), 0);
        }
        assert_eq!(tracker.assignments().len(), TRAFFIC_CLASSES.len());

        let mut other = MigrationTracker::new();
        for class in reversed {
            other.observe(class, &decision(1, Reason::HealthyDirectPreferred), 0);
        }
        assert_eq!(tracker, other, "table order must not depend on call order");
        assert_eq!(
            tracker
                .assignments()
                .iter()
                .map(|(c, _)| c.priority())
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4],
        );
    }

    #[test]
    fn failover_and_hysteresis_gated_return_for_every_class() {
        let mut health = HealthTracker::new(HealthConfig {
            min_dwell_ms: 100,
            direct_recovery_hysteresis_ms: 1_000,
            ..HealthConfig::default()
        });
        let policy = DirectFirstPolicy;
        let mut migrations = MigrationTracker::new();

        // t=0: both paths answer; the healthy Direct wins for every class.
        let both = vec![
            metrics(1, PathKind::Direct, PathState::Healthy, 0),
            metrics(2, PathKind::Relay, PathState::Healthy, 0),
        ];
        assert!(migrations
            .observe_snapshot(&both, policy, &health, 0)
            .is_empty());
        assert_eq!(migrations.assignments().len(), TRAFFIC_CLASSES.len());
        assert!(migrations
            .assignments()
            .iter()
            .all(|(_, id)| *id == PathId(1)));

        // t=100: the Direct fails; every class migrates to the Relay once.
        let mut direct_failed = metrics(1, PathKind::Direct, PathState::Failed, 100);
        direct_failed.loss_ppm = Some(1_000_000);
        let failed = vec![
            direct_failed,
            metrics(2, PathKind::Relay, PathState::Healthy, 100),
        ];
        health.observe(&failed[0], 100);
        health.observe(&failed[1], 100);
        let out = migrations.observe_snapshot(&failed, policy, &health, 100);
        assert_eq!(out.len(), TRAFFIC_CLASSES.len(), "one migration per class");
        assert!(out.iter().all(|m| m.from == PathId(1) && m.to == PathId(2)));
        assert!(out
            .iter()
            .all(|m| m.at_ms == 100 && m.reason == Reason::DirectUnavailableRelayFallback));
        assert_eq!(
            out.iter().map(|m| m.class).collect::<Vec<_>>(),
            TRAFFIC_CLASSES,
            "migration list is in schema class order"
        );

        // t=200..1100: good samples again, but the hysteresis holds the
        // recovery, so no class may return yet.
        for now in [200, 500, 900, 1_100] {
            let good = vec![
                metrics(1, PathKind::Direct, PathState::Healthy, now),
                metrics(2, PathKind::Relay, PathState::Healthy, now),
            ];
            health.observe(&good[0], now);
            health.observe(&good[1], now);
            assert_eq!(
                health.path(PathId(1)).unwrap().state,
                PathState::Failed,
                "hysteresis holds at {now}"
            );
            assert!(migrations
                .observe_snapshot(&good, policy, &health, now)
                .is_empty());
        }

        // t=1200: the good run reaches the hysteresis bound, the Direct
        // recovers, and every class returns exactly once.
        let good = vec![
            metrics(1, PathKind::Direct, PathState::Healthy, 1_200),
            metrics(2, PathKind::Relay, PathState::Healthy, 1_200),
        ];
        let recovered = health.observe(&good[0], 1_200).expect("hysteresis met");
        assert_eq!(recovered.reason, Reason::DirectRecovered);
        health.observe(&good[1], 1_200);
        let back = migrations.observe_snapshot(&good, policy, &health, 1_200);
        assert_eq!(back.len(), TRAFFIC_CLASSES.len(), "one return per class");
        assert!(back
            .iter()
            .all(|m| m.from == PathId(2) && m.to == PathId(1)));
        assert!(back
            .iter()
            .all(|m| m.at_ms == 1_200 && m.reason == Reason::HealthyDirectPreferred));
        assert!(back.iter().all(|m| m.at_ms >= recovered.at_ms));

        // The full history is out and back, nothing else.
        assert_eq!(migrations.assignments().len(), TRAFFIC_CLASSES.len());
        assert!(migrations
            .assignments()
            .iter()
            .all(|(_, id)| *id == PathId(1)));
    }

    #[test]
    fn classes_without_a_decision_are_absent_not_stale() {
        let health = HealthTracker::new(HealthConfig::default());
        let policy = DirectFirstPolicy;
        let mut migrations = MigrationTracker::new();
        // Only a Relay answers: every class that got a decision is on it.
        let relay_only = vec![metrics(2, PathKind::Relay, PathState::Healthy, 0)];
        let produced = migrations.observe_snapshot(&relay_only, policy, &health, 0);
        assert!(produced.is_empty());
        assert_eq!(
            migrations.assignments(),
            &[
                (TrafficClass::Control, PathId(2)),
                (TrafficClass::Audio, PathId(2)),
                (TrafficClass::VideoKey, PathId(2)),
                (TrafficClass::VideoDelta, PathId(2)),
                (TrafficClass::Bulk, PathId(2)),
            ]
        );
    }
}
