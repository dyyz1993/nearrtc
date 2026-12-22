//! Path health tracking: staleness, dwell time and recovery hysteresis.
//!
//! The tracker owns a [`PathHealth`] record per path and folds
//! [`PathMetrics`] samples into state transitions. Two rules are enforced
//! beyond the raw sample quality:
//!
//! * a stale sample fails a path immediately, bypassing every other guard,
//! * no transition other than one into [`PathState::Failed`] may happen
//!   before [`HealthConfig::min_dwell_ms`] has elapsed in the current state,
//!   and a Direct path additionally needs
//!   [`HealthConfig::direct_recovery_hysteresis_ms`] of continuously good
//!   samples before it may return to [`PathState::Healthy`].

use nearrtc_core::{PathId, PathKind, PathMetrics, PathState};

/// Reason attached to every health transition and scheduling decision.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReasonCode {
    // Scheduling reasons.
    /// Healthy Direct path available and preferred by policy.
    HealthyDirectPreferred,
    /// Direct unusable, healthy Relay selected instead.
    DirectUnavailableRelayFallback,
    /// Degraded Direct selected (tolerant class or last resort).
    DegradedDirectSelected,
    /// Degraded Relay selected as last resort.
    DegradedRelaySelected,
    /// Every path was rejected; no decision exists.
    NoUsablePath,
    // Scheduling-mode reasons (simulator Slice I).
    /// Striping: packet placed on this path by the capacity-weighted
    /// round robin.
    StripedByCapacity,
    /// SelectiveReplication: realtime class duplicated onto this path.
    ReplicatedRealtime,
    /// SelectiveReplication: tolerant class kept on a single path.
    BulkSinglePath,
    /// SelectiveReplication: realtime class had only one usable path to
    /// ride, so no replica exists.
    SinglePathNoReplica,
    // Health-transition reasons.
    /// Fresh, good-quality samples confirm the path.
    FreshSamplesConfirmed,
    /// Direct path recovered after sustained good samples (hysteresis met).
    DirectRecovered,
    /// Loss crossed the degraded threshold.
    LossDegraded,
    /// RTT crossed the degraded threshold.
    RttDegraded,
    /// Loss crossed the failed threshold.
    LossFailed,
    /// Ack age crossed the failed threshold.
    AckTimeoutFailed,
    /// Newest sample is older than the staleness bound.
    SampleStaleFailed,
    /// Path reports itself probing.
    PathProbing,
    /// Path is draining under operator control.
    PathDraining,
    /// A candidate transition was held back by the minimum dwell time.
    DwellHold,
    /// A Direct recovery was held back by the hysteresis window.
    HysteresisHold,
}

impl ReasonCode {
    /// Stable snake_case identifier, safe to emit in logs and artifacts.
    pub fn as_str(self) -> &'static str {
        match self {
            ReasonCode::HealthyDirectPreferred => "healthy_direct_preferred",
            ReasonCode::DirectUnavailableRelayFallback => "direct_unavailable_relay_fallback",
            ReasonCode::DegradedDirectSelected => "degraded_direct_selected",
            ReasonCode::DegradedRelaySelected => "degraded_relay_selected",
            ReasonCode::NoUsablePath => "no_usable_path",
            ReasonCode::StripedByCapacity => "striped_by_capacity",
            ReasonCode::ReplicatedRealtime => "replicated_realtime",
            ReasonCode::BulkSinglePath => "bulk_single_path",
            ReasonCode::SinglePathNoReplica => "single_path_no_replica",
            ReasonCode::FreshSamplesConfirmed => "fresh_samples_confirmed",
            ReasonCode::DirectRecovered => "direct_recovered",
            ReasonCode::LossDegraded => "loss_degraded",
            ReasonCode::RttDegraded => "rtt_degraded",
            ReasonCode::LossFailed => "loss_failed",
            ReasonCode::AckTimeoutFailed => "ack_timeout_failed",
            ReasonCode::SampleStaleFailed => "sample_stale_failed",
            ReasonCode::PathProbing => "path_probing",
            ReasonCode::PathDraining => "path_draining",
            ReasonCode::DwellHold => "dwell_hold",
            ReasonCode::HysteresisHold => "hysteresis_hold",
        }
    }
}

/// Tunables for [`HealthTracker`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HealthConfig {
    /// A path whose freshest sample is at least this old is stale. Staleness
    /// fails a path immediately and never waits for dwell or hysteresis.
    pub stale_after_ms: u64,
    /// Minimum time a path must sit in its current state before any
    /// transition that is not into [`PathState::Failed`].
    pub min_dwell_ms: u64,
    /// A Direct path needs continuously good samples for at least this long
    /// before it may recover to [`PathState::Healthy`].
    pub direct_recovery_hysteresis_ms: u64,
    /// P95 RTT at or above which a path counts as degraded.
    pub degraded_rtt_p95_ms: u32,
    /// Loss at or above which a path counts as degraded (parts per million).
    pub degraded_loss_ppm: u32,
    /// Loss at or above which a path fails immediately (parts per million).
    pub failed_loss_ppm: u32,
}

impl Default for HealthConfig {
    fn default() -> Self {
        HealthConfig {
            stale_after_ms: 5_000,
            min_dwell_ms: 1_000,
            direct_recovery_hysteresis_ms: 3_000,
            degraded_rtt_p95_ms: 300,
            degraded_loss_ppm: 20_000,
            failed_loss_ppm: 200_000,
        }
    }
}

/// Tracker state for one path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PathHealth {
    pub id: PathId,
    pub kind: PathKind,
    /// Tracker-owned state; starts at [`PathState::Probing`].
    pub state: PathState,
    /// Disabled paths never carry new traffic (operator control).
    pub disabled: bool,
    /// Time of the last state change.
    pub last_transition_ms: u64,
    /// Time of the newest accepted sample, if any was seen yet.
    pub last_sample_ms: Option<u64>,
    /// Start of the current run of continuously good samples, if one is open.
    pub good_since_ms: Option<u64>,
}

/// A single health state change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HealthTransition {
    pub id: PathId,
    pub from: PathState,
    pub to: PathState,
    pub at_ms: u64,
    pub reason: ReasonCode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Quality {
    Good,
    Degraded,
    Failed,
}

fn quality_of(metrics: &PathMetrics, config: &HealthConfig) -> Quality {
    let loss = metrics.loss_ppm.unwrap_or(0);
    if loss >= config.failed_loss_ppm {
        return Quality::Failed;
    }
    if matches!(metrics.last_ack_age_ms, Some(age) if age >= config.stale_after_ms as u32) {
        return Quality::Failed;
    }
    let rtt_bad = matches!(metrics.rtt_p95_ms, Some(rtt) if rtt >= config.degraded_rtt_p95_ms);
    let loss_bad = loss >= config.degraded_loss_ppm;
    if rtt_bad || loss_bad {
        Quality::Degraded
    } else {
        Quality::Good
    }
}

fn degraded_reason(metrics: &PathMetrics, config: &HealthConfig) -> ReasonCode {
    let loss_bad = matches!(metrics.loss_ppm, Some(loss) if loss >= config.degraded_loss_ppm);
    if loss_bad {
        ReasonCode::LossDegraded
    } else {
        ReasonCode::RttDegraded
    }
}

/// Folds [`PathMetrics`] samples into per-path health state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HealthTracker {
    config: HealthConfig,
    paths: Vec<PathHealth>,
}

impl HealthTracker {
    pub fn new(config: HealthConfig) -> Self {
        HealthTracker {
            config,
            paths: Vec::new(),
        }
    }

    pub fn config(&self) -> &HealthConfig {
        &self.config
    }

    pub fn paths(&self) -> &[PathHealth] {
        &self.paths
    }

    pub fn path(&self, id: PathId) -> Option<&PathHealth> {
        self.paths.iter().find(|p| p.id == id)
    }

    /// Registers a path; idempotent and kind-preserving.
    pub fn register(&mut self, id: PathId, kind: PathKind) {
        if !self.paths.iter().any(|p| p.id == id) {
            self.paths.push(PathHealth {
                id,
                kind,
                state: PathState::Probing,
                disabled: false,
                last_transition_ms: 0,
                last_sample_ms: None,
                good_since_ms: None,
            });
        }
    }

    /// Operator control: disabled paths never receive new traffic.
    pub fn set_disabled(&mut self, id: PathId, disabled: bool) {
        if let Some(entry) = self.paths.iter_mut().find(|p| p.id == id) {
            entry.disabled = disabled;
        }
    }

    /// A sample is stale when its timestamp is at least
    /// [`HealthConfig::stale_after_ms`] behind the current time. A missing
    /// timestamp is unknown, not stale.
    pub fn is_stale(&self, metrics: &PathMetrics, now_ms: u64) -> bool {
        matches!(metrics.sample_ts_ms, Some(ts) if now_ms.saturating_sub(ts) >= self.config.stale_after_ms)
    }

    /// Whether the path may carry new traffic right now. Failed, draining,
    /// probing, stale and disabled paths are all rejected.
    pub fn usable(&self, metrics: &PathMetrics, now_ms: u64) -> bool {
        if metrics.state != PathState::Healthy && metrics.state != PathState::Degraded {
            return false;
        }
        if self.is_stale(metrics, now_ms) {
            return false;
        }
        if let Some(entry) = self.path(metrics.id) {
            if entry.disabled {
                return false;
            }
            if entry.state != PathState::Healthy && entry.state != PathState::Degraded {
                return false;
            }
            // A path that has gone silent also stops carrying traffic even
            // before its sweep transition lands.
            if matches!(entry.last_sample_ms, Some(t) if now_ms.saturating_sub(t) >= self.config.stale_after_ms)
            {
                return false;
            }
        }
        true
    }

    /// Fails every registered path whose newest sample is at least
    /// [`HealthConfig::stale_after_ms`] old. Covers paths that stopped
    /// sending samples entirely (no sample ever arrives to be judged stale).
    /// Like sample-level staleness, this bypasses dwell and hysteresis.
    pub fn sweep(&mut self, now_ms: u64) -> Vec<HealthTransition> {
        let config = self.config;
        let mut out = Vec::new();
        for entry in &mut self.paths {
            let stale = matches!(entry.last_sample_ms, Some(t) if now_ms.saturating_sub(t) >= config.stale_after_ms);
            if stale && entry.state != PathState::Failed {
                let from = entry.state;
                entry.state = PathState::Failed;
                entry.good_since_ms = None;
                entry.last_transition_ms = now_ms;
                out.push(HealthTransition {
                    id: entry.id,
                    from,
                    to: PathState::Failed,
                    at_ms: now_ms,
                    reason: ReasonCode::SampleStaleFailed,
                });
            }
        }
        out
    }

    fn index_of(&self, id: PathId) -> Option<usize> {
        self.paths.iter().position(|p| p.id == id)
    }

    /// Folds one sample into the tracker, returning the transition that
    /// happened, if any. `now_ms` is the (monotonic, non-decreasing) time the
    /// sample was received.
    pub fn observe(&mut self, metrics: &PathMetrics, now_ms: u64) -> Option<HealthTransition> {
        if self.index_of(metrics.id).is_none() {
            self.register(metrics.id, metrics.kind);
        }
        let config = self.config;
        let idx = self.index_of(metrics.id).expect("just registered");
        let entry = &mut self.paths[idx];
        entry.last_sample_ms = Some(now_ms);
        let first_sample = entry.last_transition_ms == 0 && entry.good_since_ms.is_none();
        let first_sample = first_sample && entry.state == PathState::Probing;

        let stale = matches!(metrics.sample_ts_ms, Some(ts) if now_ms.saturating_sub(ts) >= config.stale_after_ms);
        let quality = quality_of(metrics, &config);

        // Track the run of continuously good samples before deciding so the
        // hysteresis window is measured on the sample stream itself.
        entry.good_since_ms = match quality {
            Quality::Good => entry.good_since_ms.or(Some(now_ms)),
            _ => None,
        };

        let mut to = entry.state;
        let mut reason = ReasonCode::DwellHold;

        if stale {
            // Staleness fails the path immediately, bypassing dwell and
            // hysteresis, so no new traffic lands on a silent path.
            to = PathState::Failed;
            reason = ReasonCode::SampleStaleFailed;
        } else if quality == Quality::Failed {
            to = PathState::Failed;
            reason = if matches!(metrics.loss_ppm, Some(loss) if loss >= config.failed_loss_ppm) {
                ReasonCode::LossFailed
            } else {
                ReasonCode::AckTimeoutFailed
            };
        } else {
            match metrics.state {
                PathState::Probing => {
                    if entry.state != PathState::Probing {
                        to = PathState::Probing;
                        reason = ReasonCode::PathProbing;
                    }
                }
                PathState::Draining => {
                    if entry.state != PathState::Draining {
                        to = PathState::Draining;
                        reason = ReasonCode::PathDraining;
                    }
                }
                PathState::Failed => {
                    to = PathState::Failed;
                    reason = ReasonCode::LossFailed;
                }
                PathState::Healthy | PathState::Degraded => {
                    let desired = if quality == Quality::Degraded {
                        PathState::Degraded
                    } else {
                        PathState::Healthy
                    };
                    if entry.state != desired {
                        let dwell_ok =
                            now_ms.saturating_sub(entry.last_transition_ms) >= config.min_dwell_ms;
                        let hysteresis_ok = entry.kind != PathKind::Direct
                            || desired != PathState::Healthy
                            || entry.good_since_ms.is_some_and(|since| {
                                now_ms.saturating_sub(since) >= config.direct_recovery_hysteresis_ms
                            });
                        if first_sample {
                            // Nothing to flap yet: accept the first sample.
                            to = desired;
                            reason = if desired == PathState::Healthy {
                                ReasonCode::FreshSamplesConfirmed
                            } else {
                                degraded_reason(metrics, &config)
                            };
                        } else if !dwell_ok {
                            reason = ReasonCode::DwellHold;
                        } else if !hysteresis_ok {
                            reason = ReasonCode::HysteresisHold;
                        } else {
                            to = desired;
                            reason = if desired == PathState::Healthy {
                                if entry.kind == PathKind::Direct {
                                    ReasonCode::DirectRecovered
                                } else {
                                    ReasonCode::FreshSamplesConfirmed
                                }
                            } else {
                                degraded_reason(metrics, &config)
                            };
                        }
                    }
                }
            }
        }

        if entry.state == to {
            return None;
        }
        let from = entry.state;
        entry.state = to;
        entry.last_transition_ms = now_ms;
        Some(HealthTransition {
            id: entry.id,
            from,
            to,
            at_ms: now_ms,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn reason_codes_are_snake_case_and_distinct() {
        let all = [
            ReasonCode::HealthyDirectPreferred,
            ReasonCode::DirectUnavailableRelayFallback,
            ReasonCode::DegradedDirectSelected,
            ReasonCode::DegradedRelaySelected,
            ReasonCode::NoUsablePath,
            ReasonCode::StripedByCapacity,
            ReasonCode::ReplicatedRealtime,
            ReasonCode::BulkSinglePath,
            ReasonCode::SinglePathNoReplica,
            ReasonCode::FreshSamplesConfirmed,
            ReasonCode::DirectRecovered,
            ReasonCode::LossDegraded,
            ReasonCode::RttDegraded,
            ReasonCode::LossFailed,
            ReasonCode::AckTimeoutFailed,
            ReasonCode::SampleStaleFailed,
            ReasonCode::PathProbing,
            ReasonCode::PathDraining,
            ReasonCode::DwellHold,
            ReasonCode::HysteresisHold,
        ];
        for code in all {
            assert!(code
                .as_str()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_'));
            assert!(!code.as_str().starts_with('_') && !code.as_str().ends_with('_'));
        }
        let mut names: Vec<&str> = all.iter().map(|c| c.as_str()).collect();
        names.sort_unstable();
        let unique = names.len();
        names.dedup();
        assert_eq!(names.len(), unique, "reason strings must be distinct");
        assert_eq!(
            ReasonCode::HealthyDirectPreferred.as_str(),
            "healthy_direct_preferred"
        );
        assert_eq!(
            ReasonCode::DirectUnavailableRelayFallback.as_str(),
            "direct_unavailable_relay_fallback"
        );
        assert_eq!(
            ReasonCode::SampleStaleFailed.as_str(),
            "sample_stale_failed"
        );
        assert_eq!(ReasonCode::HysteresisHold.as_str(), "hysteresis_hold");
    }

    #[test]
    fn stale_sample_fails_path_immediately_and_bypasses_dwell() {
        let mut tracker = HealthTracker::new(HealthConfig {
            stale_after_ms: 1_000,
            min_dwell_ms: 60_000,
            ..HealthConfig::default()
        });
        tracker.register(PathId(1), PathKind::Direct);
        assert!(tracker
            .observe(&metrics(1, PathKind::Direct, PathState::Healthy, 0), 0)
            .is_some());

        // Well inside the dwell window, but stale: must fail right away.
        let stale = metrics(1, PathKind::Direct, PathState::Healthy, 0);
        let t = tracker
            .observe(&stale, 1_000)
            .expect("stale must transition");
        assert_eq!(t.from, PathState::Healthy);
        assert_eq!(t.to, PathState::Failed);
        assert_eq!(t.reason, ReasonCode::SampleStaleFailed);
        assert!(!tracker.usable(&metrics(1, PathKind::Direct, PathState::Healthy, 0), 1_000));
    }

    #[test]
    fn missing_timestamp_is_unknown_not_stale() {
        let tracker = HealthTracker::new(HealthConfig::default());
        let mut m = metrics(1, PathKind::Relay, PathState::Healthy, 0);
        m.sample_ts_ms = None;
        assert!(!tracker.is_stale(&m, 1_000_000));
        assert!(tracker.usable(&m, 1_000_000));
    }

    #[test]
    fn min_dwell_blocks_non_failed_transitions() {
        let mut tracker = HealthTracker::new(HealthConfig {
            min_dwell_ms: 1_000,
            ..HealthConfig::default()
        });
        tracker.register(PathId(1), PathKind::Direct);
        tracker.observe(&metrics(1, PathKind::Direct, PathState::Healthy, 0), 0);

        let mut degraded = metrics(1, PathKind::Direct, PathState::Healthy, 500);
        degraded.loss_ppm = Some(500_000); // Failed quality: exempt from dwell.
        let t = tracker
            .observe(&degraded, 500)
            .expect("failure bypasses dwell");
        assert_eq!(t.to, PathState::Failed);
        assert_eq!(t.reason, ReasonCode::LossFailed);

        // Recovery back to Healthy is held by dwell.
        let good = metrics(1, PathKind::Direct, PathState::Healthy, 900);
        assert!(tracker.observe(&good, 900).is_none());
        assert_eq!(tracker.path(PathId(1)).unwrap().state, PathState::Failed);
    }

    #[test]
    fn direct_recovery_requires_hysteresis() {
        let mut tracker = HealthTracker::new(HealthConfig {
            min_dwell_ms: 100,
            direct_recovery_hysteresis_ms: 1_000,
            ..HealthConfig::default()
        });
        tracker.register(PathId(1), PathKind::Direct);
        tracker.observe(&metrics(1, PathKind::Direct, PathState::Healthy, 0), 0);

        let mut lossy = metrics(1, PathKind::Direct, PathState::Healthy, 200);
        lossy.rtt_p95_ms = Some(10_000); // degraded quality
        tracker.observe(&lossy, 200);
        assert_eq!(tracker.path(PathId(1)).unwrap().state, PathState::Degraded);

        // Good again from 400; hysteresis of 1000ms must elapse first.
        for now in [400, 700, 1_200, 1_300] {
            let held = tracker.observe(&metrics(1, PathKind::Direct, PathState::Healthy, now), now);
            assert_eq!(
                tracker.path(PathId(1)).unwrap().state,
                PathState::Degraded,
                "no recovery before hysteresis at {now}"
            );
            assert!(held.is_none());
        }
        let t = tracker
            .observe(
                &metrics(1, PathKind::Direct, PathState::Healthy, 1_400),
                1_400,
            )
            .expect("hysteresis satisfied");
        assert_eq!(t.to, PathState::Healthy);
        assert_eq!(t.reason, ReasonCode::DirectRecovered);
    }

    #[test]
    fn relay_recovers_without_direct_hysteresis() {
        let mut tracker = HealthTracker::new(HealthConfig {
            min_dwell_ms: 100,
            direct_recovery_hysteresis_ms: 10_000,
            ..HealthConfig::default()
        });
        tracker.register(PathId(2), PathKind::Relay);
        tracker.observe(&metrics(2, PathKind::Relay, PathState::Healthy, 0), 0);

        let mut lossy = metrics(2, PathKind::Relay, PathState::Healthy, 200);
        lossy.rtt_p95_ms = Some(10_000);
        tracker.observe(&lossy, 200);
        let t = tracker
            .observe(&metrics(2, PathKind::Relay, PathState::Healthy, 400), 400)
            .expect("relay recovery only waits for dwell");
        assert_eq!(t.to, PathState::Healthy);
        assert_eq!(t.reason, ReasonCode::FreshSamplesConfirmed);
    }

    #[test]
    fn disabled_paths_are_unusable() {
        let mut tracker = HealthTracker::new(HealthConfig::default());
        tracker.register(PathId(1), PathKind::Direct);
        tracker.observe(&metrics(1, PathKind::Direct, PathState::Healthy, 100), 100);
        let m = metrics(1, PathKind::Direct, PathState::Healthy, 200);
        assert!(tracker.usable(&m, 200));
        tracker.set_disabled(PathId(1), true);
        assert!(!tracker.usable(&m, 200));
        tracker.set_disabled(PathId(1), false);
        assert!(tracker.usable(&m, 200));
    }

    #[test]
    fn silent_path_is_swept_to_failed() {
        let mut tracker = HealthTracker::new(HealthConfig::default());
        tracker.register(PathId(1), PathKind::Direct);
        tracker.observe(&metrics(1, PathKind::Direct, PathState::Healthy, 0), 0);
        // No samples arrive at all after t=0.
        let swept = tracker.sweep(5_000);
        assert_eq!(swept.len(), 1);
        assert_eq!(swept[0].to, PathState::Failed);
        assert_eq!(swept[0].reason, ReasonCode::SampleStaleFailed);
        assert!(!tracker.usable(
            &metrics(1, PathKind::Direct, PathState::Healthy, 5_000),
            5_000
        ));
        // Idempotent: a second sweep reports nothing further.
        assert!(tracker.sweep(5_500).is_empty());
    }

    #[test]
    fn unusable_states_are_rejected() {
        let mut tracker = HealthTracker::new(HealthConfig::default());
        tracker.register(PathId(1), PathKind::Direct);
        tracker.observe(&metrics(1, PathKind::Direct, PathState::Healthy, 0), 0);
        for state in [PathState::Failed, PathState::Draining, PathState::Probing] {
            let m = metrics(1, PathKind::Direct, state, 5_000);
            assert!(!tracker.usable(&m, 5_000), "{state:?} must be unusable");
        }
    }
}
