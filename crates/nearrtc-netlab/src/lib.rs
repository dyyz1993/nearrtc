#![forbid(unsafe_code)]

pub struct NetworkProfile {
    pub name: &'static str,
    pub rtt_ms: u32,
    pub jitter_ms: u32,
    pub loss_percent: f32,
    pub rate_mbps: u32,
}
pub const PROFILES: &[NetworkProfile] = &[
    NetworkProfile {
        name: "N00-clean",
        rtt_ms: 20,
        jitter_ms: 0,
        loss_percent: 0.0,
        rate_mbps: 100,
    },
    NetworkProfile {
        name: "N01-ordinary",
        rtt_ms: 50,
        jitter_ms: 10,
        loss_percent: 1.0,
        rate_mbps: 35,
    },
    NetworkProfile {
        name: "N02-moderate",
        rtt_ms: 100,
        jitter_ms: 20,
        loss_percent: 5.0,
        rate_mbps: 35,
    },
    NetworkProfile {
        name: "N03-severe",
        rtt_ms: 200,
        jitter_ms: 50,
        loss_percent: 15.0,
        rate_mbps: 8,
    },
    NetworkProfile {
        name: "N04-extreme",
        rtt_ms: 400,
        jitter_ms: 100,
        loss_percent: 20.0,
        rate_mbps: 8,
    },
];
