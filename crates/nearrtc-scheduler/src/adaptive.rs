#![forbid(unsafe_code)]

//! Statistical, zero-wait adaptation policy for NearRTC.
//!
//! The policy is intentionally deterministic. It consumes measured network
//! samples, computes a conservative confidence bound for loss, allocates a
//! bounded FEC budget, and chooses a quality/fps pair without waiting for an
//! old frame to be repaired.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkEnvironment {
    HomeWifi,
    HotspotWifi,
    Lan,
    OverlayLan,
    P2pWifi,
    RelayWifi,
    RelayCellular,
}

impl NetworkEnvironment {
    /// Initial safe utilization of the measured link. Runtime telemetry should
    /// refine this value after the first stable window.
    pub const fn safe_utilization(self) -> f64 {
        match self {
            Self::HomeWifi => 0.82,
            Self::HotspotWifi => 0.62,
            Self::Lan => 0.95,
            Self::OverlayLan => 0.68,
            Self::P2pWifi => 0.78,
            Self::RelayWifi => 0.58 * 0.93,
            Self::RelayCellular => 0.42 * 0.93,
        }
    }

    pub const fn is_relay(self) -> bool {
        matches!(self, Self::RelayWifi | Self::RelayCellular)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QualityTier {
    Original,
    K2,
    P1080,
    P720,
}

impl QualityTier {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::K2 => "2k",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
        }
    }

    pub const fn base_bitrate_bps(self, fps: u8) -> u64 {
        match (self, fps >= 60) {
            (Self::Original, true) => 40_000_000,
            (Self::Original, false) => 24_000_000,
            (Self::K2, true) => 18_000_000,
            (Self::K2, false) => 11_000_000,
            (Self::P1080, true) => 10_000_000,
            (Self::P1080, false) => 6_000_000,
            (Self::P720, true) => 5_000_000,
            (Self::P720, false) => 3_000_000,
        }
    }

    pub const fn quality_weight(self) -> f64 {
        match self {
            Self::Original => 1.00,
            Self::K2 => 0.88,
            Self::P1080 => 0.74,
            Self::P720 => 0.52,
        }
    }

    pub const fn lower(self) -> Option<Self> {
        match self {
            Self::Original => Some(Self::K2),
            Self::K2 => Some(Self::P1080),
            Self::P1080 => Some(Self::P720),
            Self::P720 => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserQuality {
    Auto,
    Prefer(QualityTier),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderEvidence {
    Unknown,
    StableProbe,
    VariableProbe,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FreezeRisk {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueuePolicy {
    KeepLatestFrame,
    DropExpiredFrames,
}

#[derive(Clone, Copy, Debug)]
pub struct LossObservation {
    pub lost_packets: u64,
    pub total_packets: u64,
}

impl LossObservation {
    pub const fn empty() -> Self {
        Self {
            lost_packets: 0,
            total_packets: 0,
        }
    }

    pub fn observed_fraction(self) -> Option<f64> {
        if self.total_packets == 0 {
            None
        } else {
            Some((self.lost_packets as f64 / self.total_packets as f64).clamp(0.0, 1.0))
        }
    }

    /// Wilson upper confidence bound for packet loss. It prevents short
    /// samples from making the controller overly optimistic.
    pub fn wilson_upper(self, z: f64) -> Option<f64> {
        let n = self.total_packets as f64;
        let p = self.observed_fraction()?;
        let z2 = z * z;
        let denom = 1.0 + z2 / n;
        let center = (p + z2 / (2.0 * n)) / denom;
        let margin = z * ((p * (1.0 - p) / n) + z2 / (4.0 * n * n)).sqrt() / denom;
        Some((center + margin).clamp(0.0, 1.0))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Ewma {
    alpha: f64,
    value: Option<f64>,
}

impl Ewma {
    pub fn new(alpha: f64) -> Self {
        Self {
            alpha: alpha.clamp(0.001, 1.0),
            value: None,
        }
    }

    pub fn update(&mut self, sample: f64) -> f64 {
        let sample = sample.clamp(0.0, 1.0);
        let value = match self.value {
            Some(previous) => previous + self.alpha * (sample - previous),
            None => sample,
        };
        self.value = Some(value);
        value
    }

    pub const fn value(self) -> Option<f64> {
        self.value
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PolicyInput {
    pub environment: NetworkEnvironment,
    pub user_quality: UserQuality,
    pub measured_capacity_bps: u64,
    pub user_budget_bps: u64,
    pub loss_fraction: f64,
    pub loss_observation: LossObservation,
    pub rtt_ms: u32,
    pub jitter_ms: u32,
    /// 0.0 means independent/random loss, 1.0 means strongly correlated burst loss.
    pub burstiness: f64,
    pub provider: ProviderEvidence,
    pub multipath_requested: bool,
    pub independent_paths: u8,
}

impl Default for PolicyInput {
    fn default() -> Self {
        Self {
            environment: NetworkEnvironment::HomeWifi,
            user_quality: UserQuality::Auto,
            measured_capacity_bps: 80_000_000,
            user_budget_bps: 35_000_000,
            loss_fraction: 0.10,
            loss_observation: LossObservation::empty(),
            rtt_ms: 80,
            jitter_ms: 12,
            burstiness: 0.20,
            provider: ProviderEvidence::Unknown,
            multipath_requested: false,
            independent_paths: 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PolicyDecision {
    pub tier: QualityTier,
    pub fps: u8,
    pub effective_capacity_bps: u64,
    pub video_bitrate_bps: u64,
    pub total_bitrate_bps: u64,
    pub fec_redundancy: f64,
    pub estimated_frame_failure: f64,
    pub estimated_residual_packet_loss: f64,
    pub input_latency_ms: u32,
    pub freeze_risk: FreezeRisk,
    pub queue_policy: QueuePolicy,
    pub zero_wait: bool,
    pub reason: &'static str,
}

pub struct AdaptivePolicy;

#[derive(Clone, Copy, Debug)]
pub struct AdaptiveController {
    current_tier: Option<QualityTier>,
    last_transition_ms: u64,
    recovery_hold_ms: u64,
}

impl AdaptiveController {
    pub const fn new(recovery_hold_ms: u64) -> Self {
        Self {
            current_tier: None,
            last_transition_ms: 0,
            recovery_hold_ms,
        }
    }

    pub const fn current_tier(self) -> Option<QualityTier> {
        self.current_tier
    }

    /// Fast downgrade is immediate. An upgrade is accepted only after the
    /// recovery dwell time, preventing oscillation when a link is recovering.
    pub fn decide_at(&mut self, now_ms: u64, input: &PolicyInput) -> PolicyDecision {
        let candidate = AdaptivePolicy::decide(input);
        let Some(current) = self.current_tier else {
            self.current_tier = Some(candidate.tier);
            self.last_transition_ms = now_ms;
            return candidate;
        };
        let current_rank = tier_rank(current);
        let candidate_rank = tier_rank(candidate.tier);
        if candidate_rank > current_rank {
            self.current_tier = Some(candidate.tier);
            self.last_transition_ms = now_ms;
            return candidate;
        }
        if candidate_rank < current_rank
            && now_ms.saturating_sub(self.last_transition_ms) < self.recovery_hold_ms
        {
            let mut held_input = *input;
            held_input.user_quality = UserQuality::Prefer(current);
            return AdaptivePolicy::decide(&held_input);
        }
        if candidate_rank < current_rank {
            self.current_tier = Some(candidate.tier);
            self.last_transition_ms = now_ms;
        }
        candidate
    }
}

fn tier_rank(tier: QualityTier) -> u8 {
    match tier {
        QualityTier::Original => 0,
        QualityTier::K2 => 1,
        QualityTier::P1080 => 2,
        QualityTier::P720 => 3,
    }
}

impl AdaptivePolicy {
    pub fn decide(input: &PolicyInput) -> PolicyDecision {
        let loss_upper = input
            .loss_observation
            .wilson_upper(1.96)
            .unwrap_or(input.loss_fraction)
            .max(input.loss_fraction)
            .clamp(0.0, 0.95);
        let path_count = if input.multipath_requested
            && input.independent_paths >= 2
            && input.measured_capacity_bps > 15_000_000
            && input.burstiness < 0.65
        {
            input.independent_paths.clamp(2, 10)
        } else {
            1
        };
        let path_loss = (loss_upper.powi(path_count as i32)
            * (1.0 + input.burstiness.clamp(0.0, 1.0) * 1.4)
            * if input.provider == ProviderEvidence::VariableProbe {
                1.12
            } else {
                1.0
            })
        .clamp(0.0, 0.95);
        let mut fec = fec_redundancy(input, loss_upper);
        if path_count >= 2 {
            fec *= 0.88;
        }
        let effective_capacity = ((input.measured_capacity_bps as f64
            * input.environment.safe_utilization())
        .min(input.user_budget_bps as f64)
        .max(100_000.0)) as u64;

        let candidates = candidates(input.user_quality);
        let mut selected = None;
        for tier in candidates {
            let rate_60 = total_rate(tier, 60, fec);
            let rate_30 = total_rate(tier, 30, fec);
            if rate_60 <= effective_capacity {
                selected = Some((tier, 60, true));
                break;
            }
            if rate_30 <= effective_capacity {
                selected = Some((tier, 30, true));
                break;
            }
        }
        let (tier, fps, fits_budget) = selected.unwrap_or((QualityTier::P720, 30, false));
        let video_bitrate = tier.base_bitrate_bps(fps);
        let total_bitrate = total_rate(tier, fps, fec);
        let frame_count = 20_u32 + (20.0 * fec).ceil() as u32;
        let repair_count = (20.0 * fec).ceil() as u32;
        let frame_failure = binomial_tail(frame_count, repair_count, path_loss)
            * (1.0 + input.burstiness.clamp(0.0, 1.0) * 0.8);
        let residual_packet_loss =
            (path_loss * (1.0 - (fec / (1.0 + fec)).min(0.92) * 0.90)).clamp(0.0, 1.0);
        let input_latency = (35.0
            + f64::from(input.rtt_ms) / 2.0
            + f64::from(input.jitter_ms) * 0.45
            + if fps == 30 { 7.0 } else { 4.0 }) as u32;
        let headroom = effective_capacity.saturating_sub(total_bitrate);
        let freeze_risk =
            if !fits_budget || headroom < effective_capacity / 25 || frame_failure > 0.03 {
                if frame_failure > 0.08 {
                    FreezeRisk::High
                } else {
                    FreezeRisk::Medium
                }
            } else {
                FreezeRisk::Low
            };
        let reason = if !fits_budget {
            "minimum_30fps_floor_exceeded_budget"
        } else if tier != preferred_tier(input.user_quality).unwrap_or(tier) {
            "preferred_quality_downgraded_to_preserve_deadline"
        } else if fps == 30 {
            "resolution_preserved_fps_reduced_to_floor"
        } else if input.environment.is_relay() {
            "relay_low_budget_zero_wait"
        } else if loss_upper > 0.10 {
            "high_loss_fec_priority"
        } else {
            "adaptive_quality_with_headroom"
        };
        PolicyDecision {
            tier,
            fps,
            effective_capacity_bps: effective_capacity,
            video_bitrate_bps: video_bitrate,
            total_bitrate_bps: total_bitrate,
            fec_redundancy: fec,
            estimated_frame_failure: frame_failure.clamp(0.0, 1.0),
            estimated_residual_packet_loss: residual_packet_loss,
            input_latency_ms: input_latency,
            freeze_risk,
            queue_policy: if fits_budget && headroom > effective_capacity / 12 {
                QueuePolicy::KeepLatestFrame
            } else {
                QueuePolicy::DropExpiredFrames
            },
            zero_wait: true,
            reason,
        }
    }
}

fn candidates(quality: UserQuality) -> [QualityTier; 4] {
    match quality {
        UserQuality::Auto => [
            QualityTier::Original,
            QualityTier::K2,
            QualityTier::P1080,
            QualityTier::P720,
        ],
        UserQuality::Prefer(tier) => {
            let mut result = [QualityTier::P720; 4];
            let mut cursor = 0;
            let mut current = Some(tier);
            while let Some(value) = current {
                result[cursor] = value;
                cursor += 1;
                current = value.lower();
            }
            while cursor < result.len() {
                result[cursor] = QualityTier::P720;
                cursor += 1;
            }
            result
        }
    }
}

fn preferred_tier(quality: UserQuality) -> Option<QualityTier> {
    match quality {
        UserQuality::Auto => None,
        UserQuality::Prefer(tier) => Some(tier),
    }
}

fn fec_redundancy(input: &PolicyInput, loss_upper: f64) -> f64 {
    let mut fec = match loss_upper {
        x if x <= 0.005 => 0.03,
        x if x <= 0.02 => 0.08,
        x if x <= 0.05 => 0.18,
        x if x <= 0.10 => 0.38,
        x if x <= 0.15 => 0.65,
        x if x <= 0.20 => 1.00,
        _ => 1.45,
    };
    fec += input.burstiness.clamp(0.0, 1.0) * 0.45;
    if input.environment.is_relay() {
        fec += 0.12;
    }
    if input.provider == ProviderEvidence::VariableProbe {
        fec += 0.08;
    }
    fec.clamp(0.0, 2.40)
}

fn total_rate(tier: QualityTier, fps: u8, fec: f64) -> u64 {
    (tier.base_bitrate_bps(fps) as f64 * (1.0 + fec) * 1.05) as u64
}

/// Probability that more than `repair_count` packets are lost in a coded block.
pub fn binomial_tail(packet_count: u32, repair_count: u32, loss: f64) -> f64 {
    if packet_count == 0 || repair_count >= packet_count {
        return 0.0;
    }
    if loss <= 0.0 {
        return 0.0;
    }
    if loss >= 1.0 {
        return 1.0;
    }
    let p = loss.clamp(0.0, 1.0);
    let q = 1.0 - p;
    let mut term = q.powi(packet_count as i32);
    let mut tail = 0.0;
    for k in 0..=packet_count {
        if k > repair_count {
            tail += term;
        }
        if k < packet_count {
            term *= ((packet_count - k) as f64 / (k + 1) as f64) * p / q;
        }
    }
    tail.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wilson_bound_is_conservative_for_twenty_percent_loss() {
        let observation = LossObservation {
            lost_packets: 2_000,
            total_packets: 10_000,
        };
        let upper = observation.wilson_upper(1.96).unwrap();
        assert!(upper > 0.20);
        assert!(upper < 0.22);
    }

    #[test]
    fn twenty_percent_loss_and_two_k_have_zero_wait_budgeted_decision() {
        let input = PolicyInput {
            environment: NetworkEnvironment::HomeWifi,
            user_quality: UserQuality::Prefer(QualityTier::K2),
            measured_capacity_bps: 100_000_000,
            user_budget_bps: 100_000_000,
            loss_fraction: 0.20,
            loss_observation: LossObservation {
                lost_packets: 2_000,
                total_packets: 10_000,
            },
            rtt_ms: 200,
            jitter_ms: 20,
            burstiness: 0.20,
            provider: ProviderEvidence::Unknown,
            multipath_requested: false,
            independent_paths: 1,
        };
        let decision = AdaptivePolicy::decide(&input);
        assert_eq!(decision.tier, QualityTier::K2);
        assert_eq!(decision.fps, 60);
        assert!(decision.fec_redundancy > 1.0);
        assert!(decision.total_bitrate_bps < decision.effective_capacity_bps);
        assert!(decision.zero_wait);
    }

    #[test]
    fn relay_cellular_downgrades_before_it_breaks_the_deadline() {
        let input = PolicyInput {
            environment: NetworkEnvironment::RelayCellular,
            user_quality: UserQuality::Auto,
            measured_capacity_bps: 35_000_000,
            user_budget_bps: 15_000_000,
            loss_fraction: 0.20,
            loss_observation: LossObservation {
                lost_packets: 2_000,
                total_packets: 10_000,
            },
            rtt_ms: 300,
            jitter_ms: 50,
            burstiness: 0.60,
            provider: ProviderEvidence::VariableProbe,
            multipath_requested: false,
            independent_paths: 1,
        };
        let decision = AdaptivePolicy::decide(&input);
        assert_eq!(decision.tier, QualityTier::P720);
        assert!(decision.fps >= 30);
        assert!(decision.zero_wait);
    }

    #[test]
    fn independent_paths_reduce_loss_but_shared_paths_do_not_get_assumed() {
        let base = PolicyInput {
            loss_fraction: 0.20,
            loss_observation: LossObservation {
                lost_packets: 2_000,
                total_packets: 10_000,
            },
            ..PolicyInput::default()
        };
        let one = AdaptivePolicy::decide(&base);
        let two = AdaptivePolicy::decide(&PolicyInput {
            multipath_requested: true,
            independent_paths: 2,
            ..base
        });
        assert!(two.estimated_residual_packet_loss < one.estimated_residual_packet_loss);
    }

    #[test]
    fn binomial_tail_is_monotonic_in_loss() {
        let low = binomial_tail(40, 20, 0.10);
        let high = binomial_tail(40, 20, 0.20);
        assert!(high > low);
    }

    #[test]
    fn controller_downgrades_fast_and_recovers_slowly() {
        let mut controller = AdaptiveController::new(1_500);
        let constrained = PolicyInput {
            environment: NetworkEnvironment::RelayCellular,
            user_quality: UserQuality::Auto,
            measured_capacity_bps: 20_000_000,
            user_budget_bps: 10_000_000,
            loss_fraction: 0.20,
            loss_observation: LossObservation {
                lost_packets: 2_000,
                total_packets: 10_000,
            },
            rtt_ms: 200,
            jitter_ms: 60,
            burstiness: 0.60,
            provider: ProviderEvidence::VariableProbe,
            multipath_requested: false,
            independent_paths: 1,
        };
        let first = controller.decide_at(0, &constrained);
        assert_eq!(first.tier, QualityTier::P720);
        let recovered = PolicyInput {
            environment: NetworkEnvironment::Lan,
            user_quality: UserQuality::Auto,
            measured_capacity_bps: 250_000_000,
            user_budget_bps: 100_000_000,
            loss_fraction: 0.0,
            loss_observation: LossObservation {
                lost_packets: 0,
                total_packets: 10_000,
            },
            rtt_ms: 20,
            jitter_ms: 2,
            burstiness: 0.0,
            provider: ProviderEvidence::StableProbe,
            multipath_requested: false,
            independent_paths: 1,
        };
        let held = controller.decide_at(500, &recovered);
        assert_eq!(held.tier, QualityTier::P720);
        let upgraded = controller.decide_at(2_000, &recovered);
        assert_eq!(upgraded.tier, QualityTier::Original);
    }
}
