//! The three scheduling modes of the simulator, over the same input.
//!
//! All modes see the same path samples, filter them through
//! [`HealthTracker::usable`] and return a [`ModeDecision`] naming a
//! primary, optional replicas and a [`ReasonCode`]. They differ in how
//! they spread traffic:
//!
//! * [`SchedulingMode::ActiveStandby`] keeps one primary path and lets the
//!   others idle. It delegates to [`DirectFirstPolicy`], so its reasons are
//!   the direct-first ones: exactly the V0.1 baseline behaviour.
//! * [`SchedulingMode::Striping`] puts every packet on one usable path,
//!   chosen by smooth weighted round robin over the reported rate
//!   estimates: capacity-proportional share, no duplication. Unknown or
//!   zero rates count as one, so a rate-less candidate set still stripes
//!   evenly.
//! * [`SchedulingMode::SelectiveReplication`] sends realtime classes
//!   ([`TrafficClass::Control`], [`TrafficClass::Audio`],
//!   [`TrafficClass::VideoKey`]) on two paths at once, highest-capacity
//!   first, and keeps tolerant classes ([`TrafficClass::VideoDelta`],
//!   [`TrafficClass::Bulk`]) on the single highest-capacity path.
//!
//! Candidates are always ordered by ascending [`PathId`] (or by rate then
//! id), so input order never changes a decision and the same inputs replay
//! byte-identically.

use crate::health::{HealthTracker, ReasonCode};
use crate::policy::{DirectFirstPolicy, ScheduleDecision};
use nearrtc_core::{PathId, PathMetrics, TrafficClass};

/// Which strategy distributes packets over the usable paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchedulingMode {
    /// One primary path carries everything; the others stay idle.
    ActiveStandby,
    /// Every packet goes to one usable path, capacity-proportionally.
    Striping,
    /// Realtime classes ride two paths, tolerant classes one.
    SelectiveReplication,
}

impl SchedulingMode {
    /// Stable snake_case identifier, safe to emit in logs and artifacts.
    pub fn as_str(self) -> &'static str {
        match self {
            SchedulingMode::ActiveStandby => "active_standby",
            SchedulingMode::Striping => "striping",
            SchedulingMode::SelectiveReplication => "selective_replication",
        }
    }
}

/// Classes that justify paying for a second copy.
fn is_realtime(class: TrafficClass) -> bool {
    matches!(
        class,
        TrafficClass::Control | TrafficClass::Audio | TrafficClass::VideoKey
    )
}

/// One scheduling outcome of a [`ModeScheduler`]: a primary path, optional
/// replica paths and the reason.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeDecision {
    pub primary: PathId,
    pub replicas: Vec<PathId>,
    pub reason: ReasonCode,
}

impl From<&ModeDecision> for ScheduleDecision {
    fn from(d: &ModeDecision) -> Self {
        ScheduleDecision {
            primary: d.primary,
            replicas: d.replicas.clone(),
            reason: d.reason,
        }
    }
}

/// Round-robin credit bookkeeping for [`SchedulingMode::Striping`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeScheduler {
    mode: SchedulingMode,
    credits: Vec<(PathId, u64)>,
}

impl ModeScheduler {
    pub fn new(mode: SchedulingMode) -> Self {
        ModeScheduler {
            mode,
            credits: Vec::new(),
        }
    }

    pub fn mode(&self) -> SchedulingMode {
        self.mode
    }

    /// The decision for one packet of `class` at `now_ms`. Returns `None`
    /// only when every path is unusable, exactly like the baseline policy.
    pub fn decide(
        &mut self,
        samples: &[PathMetrics],
        class: TrafficClass,
        health: &HealthTracker,
        now_ms: u64,
    ) -> Option<ModeDecision> {
        // Ascending id: every mode iterates candidates in this order, so
        // input order and ties never change the outcome.
        let mut candidates: Vec<&PathMetrics> = samples
            .iter()
            .filter(|p| health.usable(p, now_ms))
            .collect();
        candidates.sort_by_key(|p| p.id.0);
        if candidates.is_empty() {
            return None;
        }
        match self.mode {
            SchedulingMode::ActiveStandby => DirectFirstPolicy
                .select(samples, class, health, now_ms)
                .map(|d| ModeDecision {
                    primary: d.primary,
                    replicas: d.replicas,
                    reason: d.reason,
                }),
            SchedulingMode::Striping => Some(self.stripe(&candidates)),
            SchedulingMode::SelectiveReplication => Some(replicate(&candidates, class)),
        }
    }

    /// Smooth weighted round robin: every candidate accumulates its rate
    /// estimate as credit, the largest credit wins the packet and pays back
    /// the total weight. Long-run share follows capacity; ties break on the
    /// lowest id.
    fn stripe(&mut self, candidates: &[&PathMetrics]) -> ModeDecision {
        let weights: Vec<u64> = candidates
            .iter()
            .map(|p| p.estimated_rate_bps.unwrap_or(0).max(1))
            .collect();
        let total = weights
            .iter()
            .fold(0u64, |acc, w| acc.saturating_add(*w))
            .max(1);

        let mut best_idx = 0usize;
        let mut best_credit = 0u64;
        let mut first = true;
        for (idx, candidate) in candidates.iter().enumerate() {
            let credit = self.credit_of(candidate.id);
            *credit = credit.saturating_add(weights[idx]);
            if first || *credit > best_credit {
                best_credit = *credit;
                best_idx = idx;
                first = false;
            }
        }
        let winner = candidates[best_idx].id;
        let credit = self.credit_of(winner);
        *credit = credit.saturating_sub(total);

        ModeDecision {
            primary: winner,
            replicas: Vec::new(),
            reason: ReasonCode::StripedByCapacity,
        }
    }

    fn credit_of(&mut self, id: PathId) -> &mut u64 {
        if let Some(pos) = self.credits.iter().position(|(pid, _)| *pid == id) {
            return &mut self.credits[pos].1;
        }
        self.credits.push((id, 0));
        let last = self.credits.len() - 1;
        &mut self.credits[last].1
    }
}

/// Highest-capacity first, ties broken by the lowest id.
fn by_capacity_desc<'a>(candidates: &[&'a PathMetrics]) -> Vec<&'a PathMetrics> {
    let mut ranked: Vec<&PathMetrics> = candidates.to_vec();
    ranked.sort_by(|a, b| {
        b.estimated_rate_bps
            .unwrap_or(0)
            .cmp(&a.estimated_rate_bps.unwrap_or(0))
            .then(a.id.0.cmp(&b.id.0))
    });
    ranked
}

fn replicate(candidates: &[&PathMetrics], class: TrafficClass) -> ModeDecision {
    let ranked = by_capacity_desc(candidates);
    let primary = ranked[0].id;
    if !is_realtime(class) {
        return ModeDecision {
            primary,
            replicas: Vec::new(),
            reason: ReasonCode::BulkSinglePath,
        };
    }
    match ranked.get(1) {
        Some(second) => ModeDecision {
            primary,
            replicas: vec![second.id],
            reason: ReasonCode::ReplicatedRealtime,
        },
        // A realtime class with only one usable path still has to go out.
        None => ModeDecision {
            primary,
            replicas: Vec::new(),
            reason: ReasonCode::SinglePathNoReplica,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::HealthConfig;
    use nearrtc_core::{PathKind, PathState};

    const CLASSES: [TrafficClass; 5] = [
        TrafficClass::Control,
        TrafficClass::Audio,
        TrafficClass::VideoKey,
        TrafficClass::VideoDelta,
        TrafficClass::Bulk,
    ];

    fn metrics(id: u16, kind: PathKind, state: PathState, rate: u64) -> PathMetrics {
        PathMetrics {
            id: PathId(id),
            kind,
            state,
            rtt_p50_ms: Some(20),
            rtt_p95_ms: Some(20),
            jitter_p95_ms: Some(2),
            loss_ppm: Some(0),
            reorder_rate_ppm: None,
            estimated_rate_bps: Some(rate),
            send_queue_bytes: 0,
            last_ack_age_ms: Some(10),
            shared_bottleneck_group: None,
            sample_ts_ms: Some(0),
            confidence: None,
        }
    }

    /// relay-10-like numbers, as in `bottleneck.rs`: Direct 1 at 8 Mbps;
    /// relay 2 at 8 Mbps; relays 3 and 4 at 6 Mbps; relay 5 degraded at
    /// 2 Mbps; relays 6 and 7 failed/draining; relays 8..11 at 8 Mbps.
    fn relay10() -> Vec<PathMetrics> {
        let m = metrics;
        vec![
            m(1, PathKind::Direct, PathState::Healthy, 8_000_000),
            m(2, PathKind::Relay, PathState::Healthy, 8_000_000),
            m(3, PathKind::Relay, PathState::Healthy, 6_000_000),
            m(4, PathKind::Relay, PathState::Healthy, 6_000_000),
            m(5, PathKind::Relay, PathState::Degraded, 2_000_000),
            m(6, PathKind::Relay, PathState::Failed, 500_000),
            m(7, PathKind::Relay, PathState::Draining, 3_000_000),
            m(8, PathKind::Relay, PathState::Healthy, 8_000_000),
            m(9, PathKind::Relay, PathState::Healthy, 8_000_000),
            m(10, PathKind::Relay, PathState::Healthy, 8_000_000),
            m(11, PathKind::Relay, PathState::Healthy, 8_000_000),
        ]
    }

    const ROUNDS: usize = 40;

    /// `ROUNDS` decisions for every class on the relay-10-like input.
    fn run_mode(mode: SchedulingMode, paths: &[PathMetrics], now_ms: u64) -> Vec<ModeDecision> {
        let health = HealthTracker::new(HealthConfig::default());
        let mut scheduler = ModeScheduler::new(mode);
        let mut out = Vec::new();
        for _ in 0..ROUNDS {
            for class in CLASSES {
                out.push(
                    scheduler
                        .decide(paths, class, &health, now_ms)
                        .expect("relay-10-like input always has a usable path"),
                );
            }
        }
        out
    }

    fn sends(decisions: &[ModeDecision]) -> Vec<(PathId, usize)> {
        let mut counts: Vec<(PathId, usize)> = Vec::new();
        for d in decisions {
            for id in std::iter::once(d.primary).chain(d.replicas.iter().copied()) {
                match counts.iter_mut().find(|(pid, _)| *pid == id) {
                    Some(entry) => entry.1 += 1,
                    None => counts.push((id, 1)),
                }
            }
        }
        counts.sort_by_key(|(id, _)| id.0);
        counts
    }

    #[test]
    fn active_standby_sends_everything_down_one_path() {
        let decisions = run_mode(SchedulingMode::ActiveStandby, &relay10(), 0);
        let counts = sends(&decisions);
        assert_eq!(
            counts,
            vec![(PathId(1), ROUNDS * CLASSES.len())],
            "active standby must keep every other path idle"
        );
        assert!(decisions.iter().all(|d| d.replicas.is_empty()));
        assert!(decisions
            .iter()
            .all(|d| d.reason == ReasonCode::HealthyDirectPreferred));
    }

    #[test]
    fn striping_spreads_by_capacity_and_skips_unusable() {
        let decisions = run_mode(SchedulingMode::Striping, &relay10(), 0);
        let counts = sends(&decisions);
        let used: Vec<PathId> = counts.iter().map(|(id, _)| *id).collect();
        for id in [PathId(6), PathId(7)] {
            assert!(!used.contains(&id), "unusable path {id:?} must stay empty");
        }
        let distinct = used.len();
        assert!(distinct >= 3, "striping must spread, used only {distinct}");
        let count = |id: u16| {
            counts
                .iter()
                .find(|(pid, _)| *pid == PathId(id))
                .map_or(0, |(_, c)| *c)
        };
        // 8 Mbps Direct 1 must out-share the 2 Mbps degraded relay 5, and
        // the two 8 Mbps relays must each out-share the 6 Mbps relays.
        assert!(count(1) > count(5), "8M vs 2M share");
        assert!(count(2) > count(3), "8M vs 6M share");
        assert!(count(11) > count(4), "8M vs 6M share");
    }

    #[test]
    fn selective_replication_copies_realtime_only() {
        let decisions = run_mode(SchedulingMode::SelectiveReplication, &relay10(), 0);
        for (i, d) in decisions.iter().enumerate() {
            let class = CLASSES[i % CLASSES.len()];
            assert!(!d.replicas.contains(&d.primary), "replica must differ");
            if is_realtime(class) {
                assert_eq!(d.replicas.len(), 1, "{class:?} must ride two paths");
                assert_eq!(d.reason, ReasonCode::ReplicatedRealtime);
            } else {
                assert!(d.replicas.is_empty(), "{class:?} must ride one path");
                assert_eq!(d.reason, ReasonCode::BulkSinglePath);
            }
            for id in &d.replicas {
                assert_ne!(*id, PathId(6));
                assert_ne!(*id, PathId(7));
            }
        }
        let counts = sends(&decisions);
        let replica_load: usize = counts
            .iter()
            .filter(|(id, _)| *id == PathId(2))
            .map(|(_, c)| c)
            .sum();
        assert!(
            replica_load >= ROUNDS * 3,
            "the second-highest-capacity path must carry the realtime copies"
        );
    }

    #[test]
    fn three_modes_produce_three_different_behaviours() {
        let standby = run_mode(SchedulingMode::ActiveStandby, &relay10(), 0);
        let striping = run_mode(SchedulingMode::Striping, &relay10(), 0);
        let replication = run_mode(SchedulingMode::SelectiveReplication, &relay10(), 0);
        assert_ne!(sends(&standby), sends(&striping));
        assert_ne!(sends(&striping), sends(&replication));
        assert_ne!(sends(&standby), sends(&replication));
    }

    #[test]
    fn failed_draining_probing_stale_and_disabled_receive_zero_packets() {
        let now = 6_000u64;
        let fresh = |mut p: PathMetrics| {
            p.sample_ts_ms = Some(now);
            p
        };
        let paths = vec![
            fresh(metrics(1, PathKind::Direct, PathState::Healthy, 8_000_000)),
            fresh(metrics(2, PathKind::Relay, PathState::Failed, 8_000_000)),
            fresh(metrics(3, PathKind::Relay, PathState::Draining, 8_000_000)),
            fresh(metrics(4, PathKind::Relay, PathState::Probing, 8_000_000)),
            // Fresh-looking metrics, but six seconds old: stale at `now`.
            metrics(5, PathKind::Relay, PathState::Healthy, 8_000_000),
            fresh(metrics(6, PathKind::Relay, PathState::Healthy, 8_000_000)),
        ];
        assert_eq!(paths[4].sample_ts_ms, Some(0));

        let mut health = HealthTracker::new(HealthConfig::default());
        health.register(PathId(6), PathKind::Relay);
        health.set_disabled(PathId(6), true);

        let forbidden = [PathId(2), PathId(3), PathId(4), PathId(5), PathId(6)];
        for mode in [
            SchedulingMode::ActiveStandby,
            SchedulingMode::Striping,
            SchedulingMode::SelectiveReplication,
        ] {
            let mut scheduler = ModeScheduler::new(mode);
            for class in CLASSES {
                let d = scheduler
                    .decide(&paths, class, &health, 6_000)
                    .expect("path 1 stays usable");
                assert_eq!(
                    d.primary,
                    PathId(1),
                    "{mode:?} {class:?} must avoid every unusable path"
                );
                for id in &d.replicas {
                    assert!(
                        !forbidden.contains(id),
                        "{mode:?} {class:?} replicated onto unusable path {id:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn mode_decisions_are_order_independent() {
        let paths = relay10();
        let reversed: Vec<PathMetrics> = paths.iter().rev().cloned().collect();
        for mode in [
            SchedulingMode::ActiveStandby,
            SchedulingMode::Striping,
            SchedulingMode::SelectiveReplication,
        ] {
            let a = run_mode(mode, &paths, 0);
            let b = run_mode(mode, &reversed, 0);
            assert_eq!(a, b, "{mode:?} must not depend on input order");
        }
    }

    #[test]
    fn no_usable_path_returns_none_in_every_mode() {
        let failed = vec![PathMetrics {
            state: PathState::Failed,
            ..relay10()[1]
        }];
        for mode in [
            SchedulingMode::ActiveStandby,
            SchedulingMode::Striping,
            SchedulingMode::SelectiveReplication,
        ] {
            let mut scheduler = ModeScheduler::new(mode);
            assert!(
                scheduler
                    .decide(
                        &failed,
                        TrafficClass::Audio,
                        &HealthTracker::new(HealthConfig::default()),
                        0
                    )
                    .is_none(),
                "{mode:?} must report no path"
            );
        }
    }

    #[test]
    fn mode_names_are_snake_case() {
        for mode in [
            SchedulingMode::ActiveStandby,
            SchedulingMode::Striping,
            SchedulingMode::SelectiveReplication,
        ] {
            assert!(mode
                .as_str()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_'));
        }
        assert_eq!(SchedulingMode::Striping.as_str(), "striping");
    }
}
