//! Time-varying link impairment for the simulator.
//!
//! Everything the network does to a packet between sender and receiver is
//! modelled here: a base delay, jitter around it, independent random loss,
//! Gilbert-Elliot two-state burst loss, a rate cap the scheduler sees as the
//! path's capacity estimate, and discrete step changes that replace the
//! whole parameter set from a point in time on.
//!
//! The model is a plain state machine driven by an explicit millisecond
//! counter — `std::time` is never touched — and all randomness comes from
//! one [`SplitMix64`] seeded from a single `seed`. Every step consumes a
//! fixed number of draws per path in a fixed order (ascending [`PathId`]:
//! jitter, burst-state transition, burst-state loss, independent loss),
//! independent of which parameters are in force, so the same seed and
//! schedule always replay byte-identically.

use crate::sim::SplitMix64;
use nearrtc_core::PathId;

/// Denominator for all part-per-million probabilities.
const PPM: u64 = 1_000_000;

/// Two-state Gilbert-Elliot burst-loss model. All probabilities are per
/// model step, in parts per million: while in the Good state drops happen
/// at [`GilbertElliotConfig::good_loss_ppm`], while in Bad at
/// [`GilbertElliotConfig::bad_loss_ppm`], and the state machine flips with
/// the two transition probabilities. Correlated drops come out of the Bad
/// dwell time, not out of a high average rate alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GilbertElliotConfig {
    /// Drop probability per step while in the Good state.
    pub good_loss_ppm: u32,
    /// Drop probability per step while in the Bad state.
    pub bad_loss_ppm: u32,
    /// Probability of flipping Good -> Bad per step.
    pub p_good_to_bad_ppm: u32,
    /// Probability of flipping Bad -> Good per step.
    pub p_bad_to_good_ppm: u32,
}

impl Default for GilbertElliotConfig {
    fn default() -> Self {
        GilbertElliotConfig {
            good_loss_ppm: 1_000,
            bad_loss_ppm: 400_000,
            p_good_to_bad_ppm: 5_000,
            p_bad_to_good_ppm: 50_000,
        }
    }
}

/// The impairment parameters in force on one path between two steps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImpairmentParams {
    /// Base delay added to every packet on this path.
    pub delay_ms: u32,
    /// Uniform jitter drawn in `-jitter_ms..=jitter_ms` around `delay_ms`.
    pub jitter_ms: u32,
    /// Independent (memoryless) drop probability per step.
    pub loss_ppm: u32,
    /// Optional burst-loss state machine layered on top of `loss_ppm`.
    pub burst: Option<GilbertElliotConfig>,
    /// Capacity ceiling reported to the scheduler as the path's rate
    /// estimate.
    pub rate_cap_bps: u64,
}

impl Default for ImpairmentParams {
    fn default() -> Self {
        ImpairmentParams {
            delay_ms: 20,
            jitter_ms: 2,
            loss_ppm: 0,
            burst: None,
            rate_cap_bps: 10_000_000,
        }
    }
}

/// A permanent parameter replacement effective from `at_ms` onward. Steps
/// never merge or decay: the newest applicable step wins wholesale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImpairmentStep {
    pub at_ms: u64,
    pub params: ImpairmentParams,
}

/// Per-path impairment schedule: initial parameters plus ordered steps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImpairmentProfile {
    pub path_id: PathId,
    pub initial: ImpairmentParams,
    /// Sorted by `at_ms`; every step replaces the parameter set in full.
    pub steps: Vec<ImpairmentStep>,
}

impl ImpairmentProfile {
    pub fn new(path_id: PathId, initial: ImpairmentParams) -> Self {
        ImpairmentProfile {
            path_id,
            initial,
            steps: Vec::new(),
        }
    }

    /// Adds a step, keeping `steps` sorted by `at_ms`.
    pub fn with_step(mut self, at_ms: u64, params: ImpairmentParams) -> Self {
        let pos = self
            .steps
            .iter()
            .position(|s| s.at_ms > at_ms)
            .unwrap_or(self.steps.len());
        self.steps.insert(pos, ImpairmentStep { at_ms, params });
        self
    }

    /// The parameters in force at `now_ms`: the initial set unless a step at
    /// or before `now_ms` replaced it (the newest such step wins).
    pub fn params_at(&self, now_ms: u64) -> ImpairmentParams {
        let mut params = self.initial;
        for step in &self.steps {
            if step.at_ms <= now_ms {
                params = step.params;
            } else {
                break;
            }
        }
        params
    }
}

/// One step of one path's impairment, as drawn by
/// [`ImpairmentModel::advance`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImpairmentSample {
    pub path_id: PathId,
    /// The explicit time this sample was drawn at.
    pub tick_ms: u64,
    /// `delay_ms` plus the jitter draw, floored at one millisecond.
    pub delay_ms: u32,
    /// Whether a packet sent on this path at this tick is lost (burst or
    /// independent loss). Every packet sent on the path within the tick
    /// shares this verdict.
    pub lost: bool,
    /// Whether the Gilbert-Elliot machine sat in the Bad state this tick.
    pub burst_bad: bool,
    /// The rate cap in force this tick.
    pub rate_cap_bps: u64,
    /// The state-conditional loss *rate* this tick (independent loss plus
    /// the burst state's own rate), as reported in path samples.
    pub effective_loss_ppm: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PathImpairment {
    profile: ImpairmentProfile,
    /// Index of the next not-yet-applied step in `profile.steps`.
    step_index: usize,
    params: ImpairmentParams,
    /// `true` while the burst machine (if any) is in the Good state.
    burst_good: bool,
}

/// The time-varying impairment state of a whole set of paths.
///
/// Paths are held in ascending [`PathId`] order regardless of the order
/// they were registered in, so registration order can never change a trace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImpairmentModel {
    rng: SplitMix64,
    paths: Vec<PathImpairment>,
    last_tick_ms: u64,
}

impl ImpairmentModel {
    /// Builds a model over `profiles`, seeded once. Panics when two
    /// profiles name the same path.
    pub fn new(seed: u64, mut profiles: Vec<ImpairmentProfile>) -> Self {
        profiles.sort_by_key(|p| p.path_id.0);
        for pair in profiles.windows(2) {
            assert!(
                pair[0].path_id != pair[1].path_id,
                "duplicate impairment profile for path {:?}",
                pair[0].path_id
            );
        }
        let paths = profiles
            .into_iter()
            .map(|profile| {
                let params = profile.params_at(0);
                PathImpairment {
                    profile,
                    step_index: 0,
                    params,
                    burst_good: true,
                }
            })
            .collect();
        ImpairmentModel {
            rng: SplitMix64::new(seed),
            paths,
            last_tick_ms: 0,
        }
    }

    /// The parameters currently in force for `path`.
    pub fn params_of(&self, path: PathId) -> Option<ImpairmentParams> {
        self.paths
            .iter()
            .find(|p| p.profile.path_id == path)
            .map(|p| p.params)
    }

    /// The paths the model tracks, in ascending [`PathId`] order.
    pub fn path_ids(&self) -> Vec<PathId> {
        self.paths.iter().map(|p| p.profile.path_id).collect()
    }

    /// Advances the model to `now_ms` (which must not go backwards),
    /// applying every step scheduled at or before `now_ms` and drawing one
    /// sample per path, returned in ascending [`PathId`] order.
    pub fn advance(&mut self, now_ms: u64) -> Vec<ImpairmentSample> {
        assert!(
            now_ms >= self.last_tick_ms,
            "impairment time moved backwards: {} after {}",
            now_ms,
            self.last_tick_ms
        );
        self.last_tick_ms = now_ms;
        let mut out = Vec::with_capacity(self.paths.len());
        for path in &mut self.paths {
            while path.step_index < path.profile.steps.len()
                && path.profile.steps[path.step_index].at_ms <= now_ms
            {
                path.params = path.profile.steps[path.step_index].params;
                path.step_index += 1;
            }
            let params = path.params;

            // Fixed draw order, always all four rolls, so the stream layout
            // never depends on the active parameters.
            let span = 2 * params.jitter_ms as u64 + 1;
            let offset = self.rng.next_below(span) as i64 - params.jitter_ms as i64;
            let delay_ms = (params.delay_ms as i64 + offset).max(1) as u32;

            let roll = self.rng.next_below(PPM);
            if let Some(ge) = params.burst {
                if path.burst_good {
                    if roll < u64::from(ge.p_good_to_bad_ppm) {
                        path.burst_good = false;
                    }
                } else if roll < u64::from(ge.p_bad_to_good_ppm) {
                    path.burst_good = true;
                }
            }
            let burst_bad = params.burst.is_some() && !path.burst_good;

            let state_loss_ppm = match (params.burst, burst_bad) {
                (Some(ge), true) => ge.bad_loss_ppm,
                (Some(ge), false) => ge.good_loss_ppm,
                (None, _) => 0,
            };
            let mut lost = self.rng.next_below(PPM) < u64::from(state_loss_ppm);
            lost |= self.rng.next_below(PPM) < u64::from(params.loss_ppm);

            out.push(ImpairmentSample {
                path_id: path.profile.path_id,
                tick_ms: now_ms,
                delay_ms,
                lost,
                burst_bad,
                rate_cap_bps: params.rate_cap_bps,
                effective_loss_ppm: params
                    .loss_ppm
                    .saturating_add(state_loss_ppm)
                    .min(1_000_000),
            });
        }
        out
    }
}

/// Longest run of consecutive lost ticks for one path, in trace order.
/// Burst loss shows up as long runs; independent loss of the same average
/// rate does not.
pub fn longest_loss_run(samples: &[ImpairmentSample], path: PathId) -> usize {
    let mut best = 0usize;
    let mut current = 0usize;
    for sample in samples.iter().filter(|s| s.path_id == path) {
        if sample.lost {
            current += 1;
            best = best.max(current);
        } else {
            current = 0;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_jitter() -> ImpairmentParams {
        ImpairmentParams {
            jitter_ms: 0,
            ..ImpairmentParams::default()
        }
    }

    fn burst_params() -> ImpairmentParams {
        ImpairmentParams {
            burst: Some(GilbertElliotConfig {
                good_loss_ppm: 0,
                bad_loss_ppm: 1_000_000,
                p_good_to_bad_ppm: 1_000,
                p_bad_to_good_ppm: 10_000,
            }),
            ..no_jitter()
        }
    }

    fn trace(seed: u64, params: ImpairmentParams, ticks: u64) -> Vec<ImpairmentSample> {
        let profile = vec![ImpairmentProfile::new(PathId(1), params)];
        let mut model = ImpairmentModel::new(seed, profile);
        let mut out = Vec::new();
        for tick in 0..ticks {
            out.extend(model.advance(tick));
        }
        out
    }

    #[test]
    fn same_seed_replays_byte_identically() {
        let run = |seed| {
            let profiles = vec![
                ImpairmentProfile::new(PathId(1), burst_params()),
                ImpairmentProfile::new(
                    PathId(2),
                    ImpairmentParams {
                        loss_ppm: 30_000,
                        ..no_jitter()
                    },
                ),
            ];
            let mut model = ImpairmentModel::new(seed, profiles);
            let mut out = Vec::new();
            for tick in 0..400 {
                out.extend(model.advance(tick * 10));
            }
            out
        };
        assert_eq!(run(7), run(7), "same seed must replay exactly");
        assert_ne!(run(7), run(8), "different seeds must diverge");
    }

    #[test]
    fn gilbert_elliot_produces_bursts_not_independent_drops() {
        // Both traces average a similar loss rate, but only the bursty one
        // stacks losses into consecutive runs.
        let bursty = trace(9, burst_params(), 2_000);
        let lost = bursty.iter().filter(|s| s.lost).count();
        let rate = lost as f64 / bursty.len() as f64;
        assert!(
            (0.03..0.20).contains(&rate),
            "bursty trace loss rate {rate} outside the modelled band"
        );
        let longest = longest_loss_run(&bursty, PathId(1));
        assert!(
            longest > 1,
            "Gilbert-Elliot must produce runs of consecutive losses, got {longest}"
        );

        // Independent loss at a much lower rate: no two consecutive losses
        // anywhere in the same trace length.
        let sparse = trace(
            9,
            ImpairmentParams {
                loss_ppm: 5_000,
                ..no_jitter()
            },
            2_000,
        );
        assert_eq!(
            longest_loss_run(&sparse, PathId(1)),
            1,
            "independent 0.5% loss must not chain into runs"
        );
    }

    #[test]
    fn steps_take_effect_at_their_tick_and_stay() {
        let stepped = ImpairmentParams {
            delay_ms: 80,
            rate_cap_bps: 4_000_000,
            ..no_jitter()
        };
        let profile = ImpairmentProfile::new(PathId(3), no_jitter()).with_step(1_000, stepped);
        assert_eq!(profile.params_at(999), no_jitter());
        assert_eq!(profile.params_at(1_000), stepped);
        assert_eq!(profile.params_at(5_000), stepped, "steps are permanent");

        let mut model = ImpairmentModel::new(11, vec![profile]);
        let before = model.advance(500).remove(0);
        assert_eq!(before.delay_ms, 20);
        assert_eq!(before.rate_cap_bps, 10_000_000);
        let at = model.advance(1_000).remove(0);
        assert_eq!(at.delay_ms, 80);
        assert_eq!(at.rate_cap_bps, 4_000_000);
        let after = model.advance(1_500).remove(0);
        assert_eq!(after.delay_ms, 80);
    }

    #[test]
    fn jitter_stays_within_bounds() {
        let params = ImpairmentParams {
            delay_ms: 100,
            jitter_ms: 5,
            ..ImpairmentParams::default()
        };
        let samples = trace(13, params, 500);
        for sample in &samples {
            assert!(
                (95..=105).contains(&sample.delay_ms),
                "delay {} outside 100 +/- 5",
                sample.delay_ms
            );
        }
        // The jitter actually moves something, it is not a constant.
        assert!(samples.iter().any(|s| s.delay_ms != 100));
    }

    #[test]
    fn paths_are_tracked_in_ascending_id_order() {
        let profiles = vec![
            ImpairmentProfile::new(PathId(3), no_jitter()),
            ImpairmentProfile::new(PathId(1), no_jitter()),
        ];
        let mut model = ImpairmentModel::new(17, profiles);
        let samples = model.advance(0);
        assert_eq!(
            samples.iter().map(|s| s.path_id).collect::<Vec<_>>(),
            vec![PathId(1), PathId(3)],
            "registration order must not leak into trace order"
        );
        assert_eq!(model.path_ids(), vec![PathId(1), PathId(3)]);
    }

    #[test]
    fn duplicate_profiles_are_rejected() {
        let profiles = vec![
            ImpairmentProfile::new(PathId(1), no_jitter()),
            ImpairmentProfile::new(PathId(1), no_jitter()),
        ];
        assert!(std::panic::catch_unwind(|| ImpairmentModel::new(1, profiles)).is_err());
    }

    #[test]
    fn time_moving_backwards_is_rejected() {
        let mut model =
            ImpairmentModel::new(1, vec![ImpairmentProfile::new(PathId(1), no_jitter())]);
        model.advance(1_000);
        assert!(std::panic::catch_unwind(move || model.advance(500)).is_err());
    }
}
