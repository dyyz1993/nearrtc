//! Lab transport for encrypted H.264 access units: the authenticated UDP
//! path, fragmentation, parity, replay and the in-order receiver shared by
//! the desktop worker (`neartc-video`) and the mobile probe viewers.
use nearrtc_core::{PathId, PathKind, PathMetrics, PathState};
use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

pub const CHUNK: usize = 1147; // 12-byte fragment header + 41-byte authenticated envelope
pub const HEADER: usize = 12;
pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const WINDOW: u32 = 4;
// A quiet UDP socket is not an end-of-stream marker. Keep the session
// available through a mobile outage, with a bounded wait if the sender exits.
pub const MEDIA_IDLE: Duration = Duration::from_secs(150);

pub fn check(valid: bool) -> io::Result<()> {
    if valid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid video record or arguments",
        ))
    }
}

// Experiment switches for the repair path, see
// docs/plans/2026-12-30-latest-repair-ab-design.md. Read once at start; every
// default reproduces the shipped behaviour.
pub struct Lab {
    pub(crate) predict: bool,
    pub(crate) one_id: bool,
    pub(crate) parallel: bool,
    pub(crate) check_delay: usize,
    /// The conceal policy for a managed receiver (`Path::set_conceal` is the
    /// in-process way): `NEARRTC_LAB_CONCEAL=1`.
    pub conceal: bool,
}
static LAB: std::sync::OnceLock<Lab> = std::sync::OnceLock::new();
pub fn lab() -> &'static Lab {
    LAB.get_or_init(|| {
        let flag = |name: &str| std::env::var(name).is_ok_and(|v| v == "1");
        let lab = Lab {
            predict: flag("NEARRTC_LAB_PREDICT"),
            one_id: flag("NEARRTC_LAB_ONE_ID"),
            parallel: flag("NEARRTC_LAB_PARALLEL"),
            check_delay: std::env::var("NEARRTC_LAB_CHECK_DELAY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(8)
                .clamp(5, 8),
            conceal: flag("NEARRTC_LAB_CONCEAL"),
        };
        eprintln!(
            "lab predict={} one_id={} parallel={} check_delay={} conceal={}",
            lab.predict, lab.one_id, lab.parallel, lab.check_delay, lab.conceal
        );
        lab
    })
}

fn metric(index: usize) -> PathMetrics {
    PathMetrics {
        id: PathId(index as u16),
        kind: if index == 0 {
            PathKind::Direct
        } else {
            PathKind::Relay
        },
        state: PathState::Healthy,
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

// With one repair shard, n equal pieces cost ceil(size/n) + (n+1)*81
// extra bytes on IPv4. Minimize that cost without exceeding the MTU.
pub const BALANCED: usize = 1 << 30;
pub fn balanced_stride(size: usize) -> usize {
    let min = size.div_ceil(CHUNK);
    let parts = (min..=5)
        .min_by_key(|n| size.div_ceil(*n) + (n + 1) * 81)
        .unwrap_or(min);
    size.div_ceil(parts)
}

#[derive(Default)]
struct Recovery {
    requests: u64,
    until: u32,
}
impl Recovery {
    fn boosted(&mut self, frame: u32, requests: u64) -> bool {
        if self.requests != requests {
            self.requests = requests;
            self.until = frame.saturating_add(8);
        }
        frame < self.until
    }
}

struct Frame {
    stride: usize,
    data: Vec<u8>,
    seen: Vec<bool>,
    remaining: usize,
    parity: BTreeMap<usize, [Vec<u8>; 2]>,
}

pub(crate) mod diagonal;
pub(crate) mod fec;
pub mod path;
pub mod receive;
pub(crate) mod replay;
pub mod send;
pub(crate) mod temporal;

pub use path::Path;
pub use receive::{receive, Events, Receiver};
