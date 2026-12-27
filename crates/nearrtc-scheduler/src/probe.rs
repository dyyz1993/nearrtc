//! Deterministic path-probe scheduling and estimation.
//!
//! This module owns the *policy* of active path probing; it performs no I/O
//! and never reads a clock. Every method takes an explicit `now_ms` and the
//! scheduler is a plain state machine, so identical inputs always produce
//! identical schedules and estimates regardless of the order in which paths
//! were registered or probed.
//!
//! - Per-path cadence: an unconfirmed path (never answered) is probed at
//!   [`ProbeConfig::probing_interval_ms`], a path with answers settles to
//!   [`ProbeConfig::interval_ms`], and a path that stopped answering backs
//!   off exponentially from [`ProbeConfig::failed_interval_ms`], growing by
//!   [`ProbeConfig::backoff_multiplier`] per extra consecutive timeout and
//!   never exceeding [`ProbeConfig::max_backoff_ms`].
//! - Probe replies and timeouts fold into a bounded window of at most
//!   [`ProbeConfig::window`] outcomes. The window produces
//!   [`PathMetrics`]: RTT P50/P95 (nearest rank over the round trips in the
//!   window), loss in parts per million, the ack age of the newest answer
//!   and the sample timestamp of the newest answer.
//! - A path that has gone silent produces a *stale declaration* sample
//!   whose timestamp is the last time the path actually answered (or the
//!   path's start when it never did). Feeding that sample to
//!   [`HealthTracker::observe`](crate::health::HealthTracker::observe)
//!   fails the path with
//!   [`ReasonCode::SampleStaleFailed`](crate::health::ReasonCode::SampleStaleFailed)
//!   as soon as the silence reaches [`ProbeConfig::stale_after_ms`];
//!   staleness bypasses dwell and hysteresis.
//!
//! [`estimated_rate_bps`] is never estimated from probes; it stays `None`
//! until a capacity estimator owns it.

use std::collections::{BTreeMap, VecDeque};

use nearrtc_core::{PathId, PathKind, PathMetrics, PathState};

/// Tunables for [`ProbeScheduler`]. All intervals are milliseconds on the
/// caller's explicit clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeConfig {
    /// Steady-state cadence for a path that has answered at least once.
    pub interval_ms: u64,
    /// Faster cadence for a path that has never answered yet.
    pub probing_interval_ms: u64,
    /// Backoff base once a path stops answering.
    pub failed_interval_ms: u64,
    /// Backoff growth factor per extra consecutive timeout.
    pub backoff_multiplier: u64,
    /// Upper bound for the exponential backoff.
    pub max_backoff_ms: u64,
    /// Consecutive timeouts after which the backoff cadence takes over.
    pub failed_after_timeouts: u32,
    /// Bounded outcome window behind the estimator.
    pub window: usize,
    /// Silence after which a path is declared stale.
    pub stale_after_ms: u64,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        ProbeConfig {
            interval_ms: 20,
            probing_interval_ms: 10,
            failed_interval_ms: 100,
            backoff_multiplier: 2,
            max_backoff_ms: 2_000,
            failed_after_timeouts: 3,
            window: 128,
            stale_after_ms: 5_000,
        }
    }
}

/// One probe outcome in the bounded window. `rtt_ms` is `None` for a probe
/// that timed out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeOutcome {
    pub at_ms: u64,
    pub rtt_ms: Option<u32>,
}

/// Counters and freshness for one path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeStats {
    pub sent: u64,
    pub replies: u64,
    pub timeouts: u64,
    pub consecutive_timeouts: u32,
    pub last_reply_ms: Option<u64>,
    pub window_len: usize,
}

#[derive(Clone, Debug)]
struct PathProbe {
    kind: PathKind,
    started_ms: u64,
    window: VecDeque<ProbeOutcome>,
    consecutive_timeouts: u32,
    last_reply_ms: Option<u64>,
    next_due_ms: u64,
    sent: u64,
    replies: u64,
    timeouts: u64,
}

impl PathProbe {
    fn new(kind: PathKind, now_ms: u64) -> Self {
        PathProbe {
            kind,
            started_ms: now_ms,
            window: VecDeque::new(),
            consecutive_timeouts: 0,
            last_reply_ms: None,
            next_due_ms: now_ms,
            sent: 0,
            replies: 0,
            timeouts: 0,
        }
    }

    /// Newest observation the path actually produced: its last reply, or its
    /// start when it never answered.
    fn ground_truth_ms(&self) -> u64 {
        self.last_reply_ms.unwrap_or(self.started_ms)
    }
}

/// Cadence in force for one path under `config`.
fn cadence_ms(config: &ProbeConfig, path: &PathProbe) -> u64 {
    if path.consecutive_timeouts >= config.failed_after_timeouts {
        let exponent = (path.consecutive_timeouts - config.failed_after_timeouts).min(32) as u32;
        let mut interval = config.failed_interval_ms.max(1);
        for _ in 0..exponent {
            let grown = interval.saturating_mul(config.backoff_multiplier.max(1));
            if grown >= config.max_backoff_ms {
                return config.max_backoff_ms;
            }
            interval = grown;
        }
        interval.min(config.max_backoff_ms)
    } else if path.replies == 0 {
        config.probing_interval_ms
    } else {
        config.interval_ms
    }
}

fn push_bounded(queue: &mut VecDeque<ProbeOutcome>, outcome: ProbeOutcome, cap: usize) {
    if cap == 0 {
        return;
    }
    if queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(outcome);
}

/// Loss over the bounded window, in parts per million. `None` while the
/// window is empty.
fn window_loss_ppm(path: &PathProbe) -> Option<u32> {
    let len = path.window.len();
    if len == 0 {
        return None;
    }
    let timeouts = path.window.iter().filter(|o| o.rtt_ms.is_none()).count();
    Some(((timeouts as u64 * 1_000_000) / len as u64) as u32)
}

/// Nearest-rank percentile over a sorted slice: the value at rank
/// `ceil(percent * n / 100)`, clamped to `1..=n`.
fn nearest_rank(sorted: &[u32], percent: u32) -> Option<u32> {
    if sorted.is_empty() {
        return None;
    }
    let rank = ((percent as usize * sorted.len()) + 99) / 100;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

fn build_metrics(id: PathId, path: &PathProbe, now_ms: u64) -> PathMetrics {
    let mut rtts: Vec<u32> = path.window.iter().filter_map(|o| o.rtt_ms).collect();
    rtts.sort_unstable();
    let rtt_p50 = nearest_rank(&rtts, 50);
    let rtt_p95 = nearest_rank(&rtts, 95);
    let jitter = rtt_p50.map(|p50| {
        let mut spread: Vec<u32> = rtts.iter().map(|rtt| rtt.abs_diff(p50)).collect();
        spread.sort_unstable();
        nearest_rank(&spread, 95)
    });
    let truth = path.ground_truth_ms();
    PathMetrics {
        id,
        kind: path.kind,
        state: PathState::Healthy,
        rtt_p50_ms: rtt_p50,
        rtt_p95_ms: rtt_p95,
        jitter_p95_ms: jitter.flatten(),
        loss_ppm: window_loss_ppm(path),
        reorder_rate_ppm: None,
        estimated_rate_bps: None,
        send_queue_bytes: 0,
        last_ack_age_ms: Some(u32::try_from(now_ms.saturating_sub(truth)).unwrap_or(u32::MAX)),
        shared_bottleneck_group: None,
        sample_ts_ms: Some(truth),
        confidence: None,
    }
}

/// Deterministic per-path probe scheduler and estimator.
///
/// Paths live in a [`BTreeMap`], so every listing is in ascending
/// [`PathId`] order and no result depends on registration order. Queries
/// ([`ProbeScheduler::next_due`], [`ProbeScheduler::due_paths`],
/// [`ProbeScheduler::sample`], [`ProbeScheduler::stale_sample`]) never
/// mutate; only `mark_sent`, `on_reply` and `on_timeout` do.
#[derive(Clone, Debug)]
pub struct ProbeScheduler {
    config: ProbeConfig,
    paths: BTreeMap<PathId, PathProbe>,
}

impl ProbeScheduler {
    pub fn new(config: ProbeConfig) -> Self {
        ProbeScheduler {
            config: ProbeConfig {
                window: config.window.max(1),
                ..config
            },
            paths: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> &ProbeConfig {
        &self.config
    }

    /// Registered path ids, ascending.
    pub fn path_ids(&self) -> Vec<PathId> {
        self.paths.keys().copied().collect()
    }

    /// Registers a path; idempotent and kind-preserving. The path is due
    /// immediately.
    pub fn register(&mut self, id: PathId, kind: PathKind, now_ms: u64) {
        self.paths
            .entry(id)
            .or_insert_with(|| PathProbe::new(kind, now_ms));
    }

    /// Counters for one path, if it is known.
    pub fn stats(&self, id: PathId) -> Option<ProbeStats> {
        let p = self.paths.get(&id)?;
        Some(ProbeStats {
            sent: p.sent,
            replies: p.replies,
            timeouts: p.timeouts,
            consecutive_timeouts: p.consecutive_timeouts,
            last_reply_ms: p.last_reply_ms,
            window_len: p.window.len(),
        })
    }

    /// Raw next-due time of one path (not clamped to a query time).
    pub fn path_due_at(&self, id: PathId) -> Option<u64> {
        self.paths.get(&id).map(|p| p.next_due_ms)
    }

    /// Next-due time of one path, clamped to `now_ms`. Identical inputs
    /// always give an identical answer.
    pub fn path_next_due(&self, id: PathId, now_ms: u64) -> Option<u64> {
        self.path_due_at(id).map(|due| due.max(now_ms))
    }

    /// Earliest next-due time across all paths, clamped to `now_ms`. The
    /// minimum over a set is order-independent.
    pub fn next_due(&self, now_ms: u64) -> Option<u64> {
        self.paths
            .values()
            .map(|p| p.next_due_ms)
            .min()
            .map(|due| due.max(now_ms))
    }

    /// Paths due at `now_ms`, ascending by [`PathId`].
    pub fn due_paths(&self, now_ms: u64) -> Vec<PathId> {
        self.paths
            .iter()
            .filter(|(_, p)| p.next_due_ms <= now_ms)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Records that a probe went out at `now_ms` and advances the path's
    /// next-due time by its current cadence. Unknown paths are registered
    /// as [`PathKind::Direct`].
    pub fn mark_sent(&mut self, id: PathId, now_ms: u64) {
        let kind = self.entry_kind(id);
        let path = self
            .paths
            .entry(id)
            .or_insert_with(|| PathProbe::new(kind, now_ms));
        path.sent = path.sent.saturating_add(1);
        let interval = cadence_ms(&self.config, path);
        path.next_due_ms = now_ms.saturating_add(interval);
    }

    /// Folds a probe reply with the measured round trip into the bounded
    /// window and resets the failure run. Unknown paths are registered as
    /// [`PathKind::Direct`].
    pub fn on_reply(&mut self, id: PathId, rtt_ms: u32, now_ms: u64) {
        let kind = self.entry_kind(id);
        let path = self
            .paths
            .entry(id)
            .or_insert_with(|| PathProbe::new(kind, now_ms));
        push_bounded(
            &mut path.window,
            ProbeOutcome {
                at_ms: now_ms,
                rtt_ms: Some(rtt_ms),
            },
            self.config.window,
        );
        path.consecutive_timeouts = 0;
        path.last_reply_ms = Some(now_ms);
        path.replies = path.replies.saturating_add(1);
    }

    /// Folds a timed-out probe into the bounded window and grows the
    /// failure run that drives the backoff. Unknown paths are registered as
    /// [`PathKind::Direct`].
    pub fn on_timeout(&mut self, id: PathId, now_ms: u64) {
        let kind = self.entry_kind(id);
        let path = self
            .paths
            .entry(id)
            .or_insert_with(|| PathProbe::new(kind, now_ms));
        push_bounded(
            &mut path.window,
            ProbeOutcome {
                at_ms: now_ms,
                rtt_ms: None,
            },
            self.config.window,
        );
        path.consecutive_timeouts = path.consecutive_timeouts.saturating_add(1);
        path.timeouts = path.timeouts.saturating_add(1);
    }

    /// A fresh [`PathMetrics`] sample for one path, built from the bounded
    /// window. `None` until the path has answered at least once: a path
    /// with no data says nothing and stays [`PathState::Probing`] until
    /// either an answer or a [`ProbeScheduler::stale_sample`] declaration
    /// arrives.
    pub fn sample(&self, id: PathId, now_ms: u64) -> Option<PathMetrics> {
        let path = self.paths.get(&id)?;
        if path.replies == 0 {
            return None;
        }
        Some(build_metrics(id, path, now_ms))
    }

    /// A stale declaration for one path: produced only once the path has
    /// been silent for at least [`ProbeConfig::stale_after_ms`]. The sample
    /// is timestamped with the last time the path actually answered (its
    /// start when it never did), so [`HealthTracker::observe`] fails the
    /// path with [`ReasonCode::SampleStaleFailed`] and bypasses dwell and
    /// hysteresis. The reported state field is still [`PathState::Healthy`]
    /// because staleness, not the state field, carries the failure.
    pub fn stale_sample(&self, id: PathId, now_ms: u64) -> Option<PathMetrics> {
        let path = self.paths.get(&id)?;
        let truth = path.ground_truth_ms();
        if now_ms.saturating_sub(truth) < self.config.stale_after_ms {
            return None;
        }
        Some(build_metrics(id, path, now_ms))
    }

    fn entry_kind(&self, id: PathId) -> PathKind {
        self.paths
            .get(&id)
            .map(|p| p.kind)
            .unwrap_or(PathKind::Direct)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::{HealthConfig, HealthTracker, HealthTransition, ReasonCode};
    use crate::sim::SplitMix64;
    use nearrtc_core::PathState as State;

    const PATH: PathId = PathId(1);

    fn scheduler() -> ProbeScheduler {
        let mut s = ProbeScheduler::new(ProbeConfig {
            interval_ms: 20,
            probing_interval_ms: 10,
            failed_interval_ms: 100,
            backoff_multiplier: 2,
            max_backoff_ms: 2_000,
            failed_after_timeouts: 3,
            window: 128,
            stale_after_ms: 1_000,
        });
        s.register(PATH, PathKind::Direct, 0);
        s
    }

    #[test]
    fn probing_is_faster_then_settles_to_steady_cadence() {
        let mut s = scheduler();
        assert_eq!(s.path_next_due(PATH, 0), Some(0));
        s.mark_sent(PATH, 0);
        assert_eq!(
            s.path_due_at(PATH),
            Some(10),
            "unconfirmed path probes fast"
        );

        s.on_reply(PATH, 5, 4);
        s.mark_sent(PATH, 4);
        assert_eq!(s.path_due_at(PATH), Some(24), "confirmed path settles");
    }

    #[test]
    fn failed_paths_back_off_exponentially_and_bounded() {
        let mut s = scheduler();
        for now in [0, 10, 20] {
            s.mark_sent(PATH, now);
            s.on_timeout(PATH, now + 1);
        }
        // Three consecutive timeouts: backoff starts at failed_interval_ms.
        let mut now = 30u64;
        let mut expected = 100u64;
        for step in 0..8u32 {
            s.mark_sent(PATH, now);
            assert_eq!(
                s.path_due_at(PATH),
                Some(now + expected),
                "step {step} should wait {expected} ms"
            );
            s.on_timeout(PATH, now + 1);
            now += 1;
            expected = (expected * 2).min(2_000);
        }
        s.mark_sent(PATH, now);
        assert_eq!(s.path_due_at(PATH), Some(now + 2_000), "backoff is capped");
    }

    #[test]
    fn a_reply_resets_the_backoff() {
        let mut s = scheduler();
        for now in [0, 10, 20] {
            s.mark_sent(PATH, now);
            s.on_timeout(PATH, now + 1);
        }
        s.mark_sent(PATH, 30);
        s.on_reply(PATH, 3, 31);
        s.mark_sent(PATH, 31);
        assert_eq!(s.path_due_at(PATH), Some(51), "back to steady cadence");
        assert_eq!(s.stats(PATH).unwrap().consecutive_timeouts, 0);
    }

    #[test]
    fn next_due_is_order_independent_and_replays_identically() {
        // One step holds one event per path. Run A registers paths in
        // ascending order and folds each step's events ascending; run B
        // registers descending and folds descending. Per-path histories are
        // identical, so every schedule and estimate must agree.
        let steps: Vec<[(PathId, bool); 2]> = vec![
            [(PathId(1), true), (PathId(2), true)],
            [(PathId(1), false), (PathId(2), true)],
            [(PathId(1), true), (PathId(2), false)],
            [(PathId(1), true), (PathId(2), false)],
        ];
        let times = [0u64, 5, 12, 60];
        let run = |descending: bool| {
            let mut s = ProbeScheduler::new(ProbeConfig::default());
            if descending {
                s.register(PathId(2), PathKind::Relay, 0);
                s.register(PathId(1), PathKind::Direct, 0);
            } else {
                s.register(PathId(1), PathKind::Direct, 0);
                s.register(PathId(2), PathKind::Relay, 0);
            }
            let mut trace = Vec::new();
            for (step, pair) in steps.iter().enumerate() {
                let now = times[step];
                let ordered: Vec<&(PathId, bool)> = if descending {
                    pair.iter().rev().collect()
                } else {
                    pair.iter().collect()
                };
                for (id, replied) in ordered {
                    s.mark_sent(*id, now);
                    if *replied {
                        s.on_reply(*id, 7, now + 2);
                    } else {
                        s.on_timeout(*id, now + 2);
                    }
                }
                trace.push((
                    s.next_due(now),
                    s.due_paths(now),
                    s.path_next_due(PathId(1), now),
                    s.stats(PathId(2)),
                ));
            }
            trace
        };
        assert_eq!(run(false), run(true), "order must not matter");
    }

    #[test]
    fn window_is_bounded_and_loss_covers_only_the_window() {
        let mut s = ProbeScheduler::new(ProbeConfig {
            window: 8,
            ..ProbeConfig::default()
        });
        s.register(PATH, PathKind::Direct, 0);
        // 16 replies, then 2 timeouts: the window keeps only the last 8.
        for i in 0..16u64 {
            s.on_reply(PATH, 5, i * 10);
        }
        s.on_timeout(PATH, 160);
        s.on_timeout(PATH, 170);
        let stats = s.stats(PATH).unwrap();
        assert_eq!(stats.window_len, 8);
        assert_eq!(stats.replies, 16);
        let m = s.sample(PATH, 171).unwrap();
        assert_eq!(
            m.loss_ppm,
            Some(250_000),
            "2 of the last 8 outcomes timed out"
        );
        assert_eq!(m.rtt_p50_ms, Some(5));
    }

    #[test]
    fn metrics_carry_percentiles_loss_and_ack_age_and_no_rate() {
        let mut s = ProbeScheduler::new(ProbeConfig {
            window: 128,
            stale_after_ms: 1_000,
            ..ProbeConfig::default()
        });
        s.register(PATH, PathKind::Direct, 0);
        for (i, rtt) in [3u32, 1, 9, 5, 7, 5, 5, 2].into_iter().enumerate() {
            s.on_reply(PATH, rtt, (i as u64) * 10);
        }
        s.on_timeout(PATH, 80);
        let m = s.sample(PATH, 90).unwrap();
        let mut rtts = vec![3, 1, 9, 5, 7, 5, 5, 2];
        rtts.sort_unstable();
        assert_eq!(rtts, vec![1, 2, 3, 5, 5, 5, 7, 9]);
        assert_eq!(m.rtt_p50_ms, Some(5), "nearest rank 50% of 8 is rank 4");
        assert_eq!(m.rtt_p95_ms, Some(9), "nearest rank 95% of 8 is rank 8");
        assert_eq!(m.loss_ppm, Some(111_111), "1 timeout of 9 outcomes");
        assert_eq!(m.last_ack_age_ms, Some(20));
        assert_eq!(m.sample_ts_ms, Some(70), "timestamp of the newest answer");
        assert_eq!(m.estimated_rate_bps, None, "probes never estimate rate");
        assert_eq!(m.state, State::Healthy);
        assert_eq!(m.id, PATH);
        assert_eq!(m.kind, PathKind::Direct);
        assert!(matches!(m.jitter_p95_ms, Some(_)));
        assert!(m.rtt_p50_ms.unwrap() <= m.rtt_p95_ms.unwrap());
    }

    #[test]
    fn sample_is_none_until_the_path_answers() {
        let mut s = scheduler();
        s.mark_sent(PATH, 0);
        s.on_timeout(PATH, 100);
        assert_eq!(s.sample(PATH, 100), None, "no data, no claim");
        assert_eq!(s.stale_sample(PATH, 100), None, "not stale yet either");
    }

    #[test]
    fn every_25th_drop_is_degraded_and_every_4th_fails() {
        let cases = [
            (25u64, State::Degraded, ReasonCode::LossDegraded, 40_000u32),
            (4, State::Failed, ReasonCode::LossFailed, 250_000),
        ];
        for (every, state, reason, loss) in cases {
            let mut s = ProbeScheduler::new(ProbeConfig {
                window: 4096,
                ..ProbeConfig::default()
            });
            s.register(PATH, PathKind::Direct, 0);
            let mut tracker = HealthTracker::new(HealthConfig::default());
            let mut transitions: Vec<HealthTransition> = Vec::new();
            for i in 1..=200u64 {
                let sent_ms = i * 20;
                s.mark_sent(PATH, sent_ms);
                let done_ms = sent_ms + 1;
                if i % every == 0 {
                    s.on_timeout(PATH, done_ms);
                } else {
                    s.on_reply(PATH, 2, done_ms);
                }
                if let Some(m) = s.sample(PATH, done_ms) {
                    if let Some(t) = tracker.observe(&m, done_ms) {
                        transitions.push(t);
                    }
                }
                for t in tracker.sweep(done_ms) {
                    transitions.push(t);
                }
            }
            let m = s.sample(PATH, 200 * 20 + 2).unwrap();
            assert_eq!(m.loss_ppm, Some(loss), "every {every}th probe lost");
            assert_eq!(
                tracker.path(PATH).unwrap().state,
                state,
                "every {every}th probe lost"
            );
            let last = transitions
                .last()
                .unwrap_or_else(|| panic!("no transitions for {every}"));
            assert_eq!(last.reason, reason, "every {every}th probe lost");
            assert_eq!(last.to, state);
        }
    }

    #[test]
    fn silence_is_declared_stale_from_the_last_ground_truth() {
        let mut s = scheduler();
        s.mark_sent(PATH, 0);
        s.on_reply(PATH, 4, 5);
        assert_eq!(
            s.stale_sample(PATH, 1_000),
            None,
            "fresh answers are not stale"
        );
        let m = s
            .stale_sample(PATH, 1_005)
            .expect("silence since 5 ms is stale at 1005");
        assert_eq!(
            m.sample_ts_ms,
            Some(5),
            "declaration points at the last answer"
        );
        assert_eq!(m.last_ack_age_ms, Some(1_000));

        let mut tracker = HealthTracker::new(HealthConfig {
            stale_after_ms: 1_000,
            ..HealthConfig::default()
        });
        let t = tracker
            .observe(&m, 1_005)
            .expect("stale declaration must fail the path");
        assert_eq!(t.from, State::Probing);
        assert_eq!(t.to, State::Failed);
        assert_eq!(t.reason, ReasonCode::SampleStaleFailed);
    }

    #[test]
    fn a_path_that_never_answered_is_declared_stale_from_its_start() {
        let mut s = scheduler();
        s.register(PATH, PathKind::Direct, 0);
        for now in (0..250u64).step_by(20) {
            s.mark_sent(PATH, now);
            s.on_timeout(PATH, now + 1);
            assert_eq!(
                s.stale_sample(PATH, now + 1),
                None,
                "not yet stale at {now}"
            );
        }
        let m = s
            .stale_sample(PATH, 1_000)
            .expect("stale exactly at stale_after_ms");
        assert_eq!(m.sample_ts_ms, Some(0));
        assert_eq!(m.loss_ppm, Some(1_000_000), "window is all timeouts");
        assert_eq!(m.rtt_p50_ms, None);
        assert_eq!(m.estimated_rate_bps, None);
        let mut tracker = HealthTracker::new(HealthConfig {
            stale_after_ms: 1_000,
            ..HealthConfig::default()
        });
        let t = tracker.observe(&m, 1_000).expect("must fail");
        assert_eq!(t.reason, ReasonCode::SampleStaleFailed);
    }

    #[test]
    fn every_produced_sample_is_accepted_by_the_health_tracker() {
        for seed in 0..64u64 {
            let mut mix = SplitMix64::new(seed);
            let mut s = ProbeScheduler::new(ProbeConfig {
                interval_ms: 20,
                probing_interval_ms: 10,
                failed_interval_ms: 100,
                backoff_multiplier: 2,
                max_backoff_ms: 500,
                failed_after_timeouts: 3,
                window: 32,
                stale_after_ms: 200,
            });
            s.register(PATH, PathKind::Direct, 0);
            s.register(PathId(2), PathKind::Relay, 0);
            let mut tracker = HealthTracker::new(HealthConfig {
                stale_after_ms: 200,
                min_dwell_ms: 50,
                direct_recovery_hysteresis_ms: 100,
                ..HealthConfig::default()
            });
            let mut now = 0u64;
            for _ in 0..400 {
                now += mix.next_u64() % 40;
                for id in s.path_ids() {
                    match mix.next_u64() % 4 {
                        0..=1 => {
                            s.mark_sent(id, now);
                            if mix.next_u64() % 8 < 5 {
                                let rtt = (mix.next_u64() % 600) as u32;
                                s.on_reply(id, rtt, now + 1);
                            } else {
                                s.on_timeout(id, now + 1);
                            }
                        }
                        2 => s.mark_sent(id, now),
                        _ => s.on_timeout(id, now),
                    }
                    let sample_now = now + 1;
                    for produced in [s.sample(id, sample_now), s.stale_sample(id, sample_now)] {
                        if let Some(m) = produced {
                            // Estimator invariants on every produced sample.
                            assert_eq!(m.id, id);
                            assert_eq!(m.estimated_rate_bps, None);
                            assert!(matches!(m.sample_ts_ms, Some(ts) if ts <= sample_now));
                            assert!(m.loss_ppm.map(|loss| loss <= 1_000_000).unwrap_or(true));
                            if let (Some(p50), Some(p95)) = (m.rtt_p50_ms, m.rtt_p95_ms) {
                                assert!(p50 <= p95, "seed {seed}: p50 {p50} > p95 {p95}");
                            }
                            tracker.observe(&m, sample_now); // must never panic
                        }
                    }
                    let _ = tracker.sweep(sample_now);
                }
            }
        }
    }

    #[test]
    fn due_paths_and_next_due_are_sorted_and_clamped() {
        let mut s = ProbeScheduler::new(ProbeConfig::default());
        s.register(PathId(3), PathKind::Direct, 0);
        s.register(PathId(1), PathKind::Direct, 0);
        s.register(PathId(2), PathKind::Direct, 0);
        s.mark_sent(PathId(1), 0);
        s.mark_sent(PathId(2), 0);
        s.mark_sent(PathId(3), 0);
        assert_eq!(s.due_paths(10), vec![PathId(1), PathId(2), PathId(3)]);
        s.on_reply(PathId(1), 4, 2); // path 1 settles to the slower cadence
        s.mark_sent(PathId(1), 5);
        assert_eq!(s.path_due_at(PathId(1)), Some(25));
        assert_eq!(s.due_paths(10), vec![PathId(2), PathId(3)]);
        assert_eq!(s.next_due(0), Some(10), "earliest scheduled time");
        assert_eq!(
            s.next_due(1_000),
            Some(1_000),
            "everything due in the past is due now"
        );
        assert_eq!(s.due_paths(25), vec![PathId(1), PathId(2), PathId(3)]);
    }
}
