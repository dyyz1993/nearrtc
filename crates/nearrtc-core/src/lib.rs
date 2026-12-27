#![forbid(unsafe_code)]

mod relay;
mod reliability;
mod session;

pub use relay::{RelayAuth, RelayAuthError, RelayAuthEvent, RelayAuthState, RelayAuthTransition};
pub use reliability::{
    Outgoing, Pushed, RecvBuffer, Reject, Released, ReorderConfig, SendSequencer, Seq, Stats,
};
pub use session::{Direction, ModelError, SessionId, SessionPaths, MAX_RELAY_PATHS};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PathId(pub u16);
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathKind {
    Direct,
    Relay,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathState {
    Probing,
    Healthy,
    Degraded,
    Failed,
    Draining,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrafficClass {
    Control,
    Audio,
    VideoKey,
    VideoDelta,
    Bulk,
}

impl TrafficClass {
    /// Scheduling priority: lower value wins, [`TrafficClass::Control`] is
    /// the highest priority class.
    pub fn priority(self) -> u8 {
        match self {
            TrafficClass::Control => 0,
            TrafficClass::Audio => 1,
            TrafficClass::VideoKey => 2,
            TrafficClass::VideoDelta => 3,
            TrafficClass::Bulk => 4,
        }
    }

    /// Default end-to-end delivery deadline for a packet of this class.
    pub fn default_deadline_ms(self) -> u32 {
        match self {
            TrafficClass::Control => 250,
            TrafficClass::Audio => 50,
            TrafficClass::VideoKey => 200,
            TrafficClass::VideoDelta => 100,
            TrafficClass::Bulk => 5_000,
        }
    }
}

/// How trustworthy a path's measurements currently are. `None` on
/// [`PathMetrics::confidence`] means no confidence estimate exists yet, not
/// that confidence is zero.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathMetrics {
    pub id: PathId,
    pub kind: PathKind,
    pub state: PathState,
    pub rtt_p50_ms: Option<u32>,
    pub rtt_p95_ms: Option<u32>,
    pub jitter_p95_ms: Option<u32>,
    pub loss_ppm: Option<u32>,
    pub reorder_rate_ppm: Option<u32>,
    pub estimated_rate_bps: Option<u64>,
    pub send_queue_bytes: u64,
    pub last_ack_age_ms: Option<u32>,
    pub shared_bottleneck_group: Option<u16>,
    pub sample_ts_ms: Option<u64>,
    pub confidence: Option<Confidence>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probing_metrics() -> PathMetrics {
        PathMetrics {
            id: PathId(1),
            kind: PathKind::Direct,
            state: PathState::Probing,
            rtt_p50_ms: None,
            rtt_p95_ms: None,
            jitter_p95_ms: None,
            loss_ppm: None,
            reorder_rate_ppm: None,
            estimated_rate_bps: None,
            send_queue_bytes: 0,
            last_ack_age_ms: None,
            shared_bottleneck_group: None,
            sample_ts_ms: None,
            confidence: None,
        }
    }

    #[test]
    fn absent_measurement_is_not_zero() {
        let m = probing_metrics();
        assert_eq!(m.rtt_p50_ms, None);
        assert_eq!(m.rtt_p95_ms, None);
        assert_eq!(m.jitter_p95_ms, None);
        assert_eq!(m.loss_ppm, None);
        assert_eq!(m.reorder_rate_ppm, None);
        assert_eq!(m.estimated_rate_bps, None);
        assert_eq!(m.last_ack_age_ms, None);
        assert_eq!(m.shared_bottleneck_group, None);
        assert_eq!(m.sample_ts_ms, None);
        assert_eq!(m.confidence, None);
    }

    #[test]
    fn control_is_the_highest_priority_class() {
        let classes = [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ];
        assert_eq!(TrafficClass::Control.priority(), 0);
        for pair in classes.windows(2) {
            assert!(
                pair[0].priority() < pair[1].priority(),
                "{:?} should outrank {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn traffic_classes_have_deadlines() {
        for class in [
            TrafficClass::Control,
            TrafficClass::Audio,
            TrafficClass::VideoKey,
            TrafficClass::VideoDelta,
            TrafficClass::Bulk,
        ] {
            assert!(
                class.default_deadline_ms() > 0,
                "{:?} has no deadline",
                class
            );
        }
    }
}
