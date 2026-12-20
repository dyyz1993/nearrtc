#![forbid(unsafe_code)]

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

#[derive(Clone, Debug)]
pub struct PathMetrics {
    pub id: PathId,
    pub kind: PathKind,
    pub state: PathState,
    pub rtt_p50_ms: Option<u32>,
    pub rtt_p95_ms: Option<u32>,
    pub jitter_p95_ms: Option<u32>,
    pub loss_ppm: Option<u32>,
    pub estimated_rate_bps: Option<u64>,
    pub send_queue_bytes: u64,
    pub last_ack_age_ms: Option<u32>,
    pub shared_bottleneck_group: Option<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_measurement_is_not_zero() {
        let m = PathMetrics {
            id: PathId(1),
            kind: PathKind::Direct,
            state: PathState::Probing,
            rtt_p50_ms: None,
            rtt_p95_ms: None,
            jitter_p95_ms: None,
            loss_ppm: None,
            estimated_rate_bps: None,
            send_queue_bytes: 0,
            last_ack_age_ms: None,
            shared_bottleneck_group: None,
        };
        assert_eq!(m.rtt_p50_ms, None);
    }
}
