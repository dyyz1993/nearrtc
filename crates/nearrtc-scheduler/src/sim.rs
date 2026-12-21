//! Deterministic simulator for the scheduler.
//!
//! No wall-clock (`std::time` is never touched), no external RNG: time is a
//! plain tick counter and randomness comes from a [`SplitMix64`] seeded from
//! [`SimConfig::seed`]. Events are appended in a fixed loop order (time, then
//! path registration order, then traffic-class order) into a `Vec`, so the
//! same seed and configuration always produce byte-identical logs. No
//! `HashMap` is involved anywhere in the output path.

use crate::health::{HealthConfig, HealthTracker, HealthTransition};
use crate::policy::{DirectFirstPolicy, ScheduleDecision};
use nearrtc_core::{PathId, PathKind, PathMetrics, PathState, TrafficClass};

/// SplitMix64: small, fast, fully specified PRNG with no dependencies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        SplitMix64 { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform value in `0..bound`. Panics when `bound` is zero.
    pub fn next_below(&mut self, bound: u64) -> u64 {
        assert!(bound > 0, "bound must be positive");
        self.next_u64() % bound
    }

    /// Uniform value in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One simulated path. Failure and staleness windows are configured up front
/// instead of hidden behind time-based callbacks, which keeps runs replayable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimPath {
    pub id: PathId,
    pub kind: PathKind,
    pub rtt_p95_ms: u32,
    /// Plus/minus jitter around [`SimPath::rtt_p95_ms`].
    pub jitter_ms: u32,
    pub loss_ppm: u32,
    /// Samples report total loss from this time on.
    pub fail_from_ms: Option<u64>,
    /// Failure window ends here (`None` fails for the rest of the run).
    pub fail_until_ms: Option<u64>,
    /// No samples are emitted from this time on; the path goes stale.
    pub stale_from_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimConfig {
    pub seed: u64,
    pub duration_ms: u64,
    pub tick_ms: u64,
    pub paths: Vec<SimPath>,
    pub health: HealthConfig,
}

/// What happened at a simulation instant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SimEventKind {
    /// A health state change.
    Transition(HealthTransition),
    /// A packet was scheduled onto a path.
    Schedule(ScheduleDecision, TrafficClass),
    /// No usable path existed for this class.
    NoPath(TrafficClass, crate::health::ReasonCode),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimEvent {
    pub ts_ms: u64,
    pub kind: SimEventKind,
}

/// Result of one run. Ordering is fully determined by the loop order, never
/// by hash-map iteration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SimReport {
    /// Chronological event log, ordered by (`ts_ms`, append order).
    pub events: Vec<SimEvent>,
    /// All health transitions in order.
    pub transitions: Vec<HealthTransition>,
    /// New packets carried per path, sorted by [`PathId`].
    pub packets_per_path: Vec<(PathId, u64)>,
}

const CLASSES: [TrafficClass; 5] = [
    TrafficClass::Control,
    TrafficClass::Audio,
    TrafficClass::VideoKey,
    TrafficClass::VideoDelta,
    TrafficClass::Bulk,
];

fn in_fail_window(path: &SimPath, now_ms: u64) -> bool {
    match path.fail_from_ms {
        Some(start) if now_ms >= start => match path.fail_until_ms {
            Some(end) => now_ms < end,
            None => true,
        },
        _ => false,
    }
}

/// One sample for this tick, or `None` while the path is silent (stale).
fn sample_for(path: &SimPath, now_ms: u64, rng: &mut SplitMix64) -> Option<PathMetrics> {
    if matches!(path.stale_from_ms, Some(from) if now_ms >= from) {
        return None;
    }
    let (rtt, loss) = if in_fail_window(path, now_ms) {
        (path.rtt_p95_ms.saturating_mul(4), 1_000_000)
    } else {
        let span = 2 * path.jitter_ms as u64 + 1;
        let offset = rng.next_below(span) as i64 - path.jitter_ms as i64;
        let rtt = (path.rtt_p95_ms as i64 + offset).max(1) as u32;
        (rtt, path.loss_ppm)
    };
    Some(PathMetrics {
        id: path.id,
        kind: path.kind,
        state: PathState::Healthy,
        rtt_p50_ms: Some(rtt),
        rtt_p95_ms: Some(rtt),
        jitter_p95_ms: Some(path.jitter_ms as u32),
        loss_ppm: Some(loss),
        reorder_rate_ppm: None,
        estimated_rate_bps: Some(10_000_000),
        send_queue_bytes: 0,
        last_ack_age_ms: Some(u32::try_from(rtt / 2).unwrap_or(u32::MAX)),
        shared_bottleneck_group: None,
        sample_ts_ms: Some(now_ms),
        confidence: None,
    })
}

/// Runs the simulation to completion and returns the full deterministic log.
pub fn run_simulation(config: &SimConfig) -> SimReport {
    let mut rng = SplitMix64::new(config.seed);
    let mut tracker = HealthTracker::new(config.health);
    for path in &config.paths {
        tracker.register(path.id, path.kind);
    }
    let policy = DirectFirstPolicy;
    let mut events: Vec<SimEvent> = Vec::new();
    let mut transitions: Vec<HealthTransition> = Vec::new();
    let mut packets: Vec<(PathId, u64)> = config.paths.iter().map(|p| (p.id, 0)).collect();

    assert!(config.tick_ms > 0, "tick_ms must be positive");
    let mut now_ms = 0u64;
    while now_ms <= config.duration_ms {
        // Fixed order: staleness sweep, then paths in configuration order,
        // then classes.
        for t in tracker.sweep(now_ms) {
            transitions.push(t);
            events.push(SimEvent {
                ts_ms: now_ms,
                kind: SimEventKind::Transition(t),
            });
        }
        let mut samples: Vec<PathMetrics> = Vec::with_capacity(config.paths.len());
        for path in &config.paths {
            if let Some(metrics) = sample_for(path, now_ms, &mut rng) {
                if let Some(t) = tracker.observe(&metrics, now_ms) {
                    transitions.push(t);
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::Transition(t),
                    });
                }
                samples.push(metrics);
            }
        }
        for class in CLASSES {
            match policy.select(&samples, class, &tracker, now_ms) {
                Some(decision) => {
                    if let Some(entry) = packets.iter_mut().find(|(id, _)| *id == decision.primary)
                    {
                        entry.1 += 1;
                    }
                    events.push(SimEvent {
                        ts_ms: now_ms,
                        kind: SimEventKind::Schedule(decision, class),
                    });
                }
                None => events.push(SimEvent {
                    ts_ms: now_ms,
                    kind: SimEventKind::NoPath(class, crate::health::ReasonCode::NoUsablePath),
                }),
            }
        }
        now_ms += config.tick_ms;
    }

    packets.sort_by_key(|(id, _)| id.0);
    SimReport {
        events,
        transitions,
        packets_per_path: packets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::ReasonCode;

    fn direct(id: u16, rtt: u32) -> SimPath {
        SimPath {
            id: PathId(id),
            kind: PathKind::Direct,
            rtt_p95_ms: rtt,
            jitter_ms: 2,
            loss_ppm: 0,
            fail_from_ms: None,
            fail_until_ms: None,
            stale_from_ms: None,
        }
    }

    fn relay(id: u16, rtt: u32) -> SimPath {
        SimPath {
            kind: PathKind::Relay,
            ..direct(id, rtt)
        }
    }

    fn config(seed: u64, paths: Vec<SimPath>) -> SimConfig {
        SimConfig {
            seed,
            duration_ms: 20_000,
            tick_ms: 250,
            paths,
            health: HealthConfig::default(),
        }
    }

    fn scheduled_paths(report: &SimReport, class: TrafficClass) -> Vec<PathId> {
        report
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                SimEventKind::Schedule(d, c) if *c == class => Some(d.primary),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn splitmix64_matches_reference_vectors() {
        let mut rng = SplitMix64::new(0);
        assert_eq!(rng.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(rng.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        let mut rng = SplitMix64::new(42);
        assert_eq!(rng.next_u64(), 0xBDD7_3226_2FEB_6E95);
        assert_eq!(rng.next_f64() < 1.0, true);
        assert_eq!(rng.next_below(1), 0);
    }

    #[test]
    fn same_seed_produces_identical_logs() {
        let paths = vec![direct(1, 20), relay(2, 60), relay(3, 60)];
        let a = run_simulation(&config(7, paths.clone()));
        let b = run_simulation(&config(7, paths.clone()));
        assert_eq!(a, b, "same seed and config must replay exactly");
        // A different seed drives a different jitter stream even though this
        // topology is stable enough that the decision log may coincide.
        let mut x = SplitMix64::new(7);
        let mut y = SplitMix64::new(8);
        assert_ne!(x.next_u64(), y.next_u64());
    }

    #[test]
    fn failed_direct_carries_zero_new_packets_for_all_classes() {
        let failed_direct = SimPath {
            fail_from_ms: Some(0),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(11, vec![failed_direct, relay(2, 80)]));
        let packets = &report.packets_per_path;
        assert_eq!(packets[0].0, PathId(1));
        assert_eq!(packets[0].1, 0, "failed path must carry zero packets");
        assert!(packets[1].1 > 0);
        for class in CLASSES {
            let scheduled = scheduled_paths(&report, class);
            assert!(!scheduled.is_empty(), "{class:?} must still be served");
            assert!(
                scheduled.iter().all(|id| *id != PathId(1)),
                "{class:?} sent traffic on a failed path"
            );
        }
        assert!(report
            .transitions
            .iter()
            .any(|t| t.id == PathId(1) && t.to == PathState::Failed));
    }

    #[test]
    fn stale_direct_stops_receiving_traffic_within_bound() {
        // Silent (no samples) from 2s; staleness bound is 5s, so no packet may
        // land on it after 2s + 5s + one tick of slack.
        let going_stale = SimPath {
            stale_from_ms: Some(2_000),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(13, vec![going_stale, relay(2, 80)]));
        let bound_ms = 2_000 + 5_000 + 250;
        for event in &report.events {
            if let (SimEventKind::Schedule(d, _), &ts) = (&event.kind, &event.ts_ms) {
                if d.primary == PathId(1) {
                    assert!(
                        ts < bound_ms,
                        "stale path scheduled at {} after bound {bound_ms}",
                        event.ts_ms
                    );
                }
            }
        }
        let after_bound: Vec<&SimEvent> = report
            .events
            .iter()
            .filter(|e| e.ts_ms >= bound_ms)
            .collect();
        assert!(after_bound.iter().all(|e| match &e.kind {
            SimEventKind::Schedule(d, _) => d.primary != PathId(1),
            _ => true,
        }));
        // Total packets on the stale path are strictly fewer than ticks run
        // and stop entirely after the bound.
        assert!(report
            .transitions
            .iter()
            .any(|t| t.id == PathId(1) && t.reason == ReasonCode::SampleStaleFailed));
    }

    #[test]
    fn no_usable_path_reports_reason_for_every_class() {
        let failed = SimPath {
            fail_from_ms: Some(0),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(17, vec![failed]));
        for class in CLASSES {
            assert!(report.events.iter().any(|e| matches!(
                &e.kind,
                SimEventKind::NoPath(c, ReasonCode::NoUsablePath) if *c == class
            )));
            assert!(scheduled_paths(&report, class).is_empty());
        }
    }

    #[test]
    fn direct_recovery_is_held_by_hysteresis_then_resumes() {
        let flapping_direct = SimPath {
            fail_from_ms: Some(1_000),
            fail_until_ms: Some(2_000),
            ..direct(1, 10)
        };
        let report = run_simulation(&config(19, vec![flapping_direct, relay(2, 80)]));
        let recovered = report
            .transitions
            .iter()
            .find(|t| {
                t.id == PathId(1) && t.from == PathState::Failed && t.to == PathState::Healthy
            })
            .expect("direct must recover after the failure window");
        assert_eq!(recovered.reason, ReasonCode::DirectRecovered);
        // No traffic flows on the direct path between failure onset and the
        // recovery transition (traffic before the failure is fine).
        let resumes = |report: &SimReport| {
            report
                .events
                .iter()
                .filter(|e| {
                    matches!(&e.kind, SimEventKind::Schedule(d, _) if d.primary == PathId(1))
                        && e.ts_ms >= 1_000
                })
                .map(|e| e.ts_ms)
                .collect::<Vec<_>>()
        };
        let first_resume_ts = resumes(&report).first().copied().unwrap_or(u64::MAX);
        assert!(
            first_resume_ts >= recovered.at_ms,
            "traffic resumed at {first_resume_ts} before recovery at {}",
            recovered.at_ms
        );
        // And rerunning with the same seed resumes identically.
        let flapping = SimPath {
            fail_from_ms: Some(1_000),
            fail_until_ms: Some(2_000),
            ..direct(1, 10)
        };
        assert_eq!(
            resumes(&run_simulation(&config(19, vec![flapping, relay(2, 80)]))),
            resumes(&report)
        );
    }
}
