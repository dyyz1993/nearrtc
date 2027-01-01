//! Sender: fragments, parity and pacing for one access unit stream.
use super::{
    balanced_stride, check, diagonal, fec, metric, temporal, Path, Recovery, BALANCED, CHUNK,
    HEADER, MAX_FRAME,
};
use nearrtc_core::{PathMetrics, PathState, TrafficClass};
use nearrtc_scheduler::{HealthConfig, HealthTracker, ModeScheduler, SchedulingMode};
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) fn delayed_packets(id: u32, frame: &[u8]) -> Vec<Vec<u8>> {
    let small = frame.len() <= temporal::MAX;
    let stride = if small { frame.len() } else { CHUNK };
    frame
        .chunks(stride)
        .enumerate()
        .map(|(i, chunk)| {
            let mut msg = Vec::with_capacity(HEADER + chunk.len());
            let kind = if small { temporal::DATA } else { i as u32 };
            msg.extend_from_slice(&(frame.len() as u32).to_be_bytes());
            msg.extend_from_slice(&id.to_be_bytes());
            msg.extend_from_slice(&kind.to_be_bytes());
            msg.extend_from_slice(chunk);
            msg
        })
        .collect()
}

/// The frame flags, in the top bits of the size word on the quick arms.
/// These are the supervisor's local flags; they never reach a media length.
pub const PAUSE: u32 = 1 << 31;
pub const INDEPENDENT: u32 = 1 << 30;
pub const DELAYED: u32 = 1 << 29;
const SIZE: u32 = 0x1fff_ffff;

/// One access unit stream going out over its paths. Frames go in one at a
/// time with [`Sender::push`]: the worker reads them from stdin, a host app
/// calls from its encoder loop.
pub struct Sender {
    sockets: Vec<Arc<Path>>,
    /// The frames the stream will have; 0 when it is open ended.
    count: u32,
    mirror: bool,
    protect: bool,
    light: bool,
    balanced: bool,
    quick: bool,
    scheduler: ModeScheduler,
    metrics: Vec<PathMetrics>,
    health: HealthTracker,
    wire: Vec<u8>,
    sent: Vec<u64>,
    errors: Vec<u64>,
    skipped: Vec<u64>,
    recovery: Recovery,
    delay: diagonal::Sender,
    group: temporal::Group,
    pushed: u32,
    finished: bool,
}

impl Sender {
    /// Starts each path's own thread. `count` is 0 for a stream without a
    /// known length (the last-frame flush then never fires on its own).
    pub fn new(
        sockets: &[Arc<Path>],
        count: u32,
        mirror: bool,
        protect: bool,
        light: bool,
        balanced: bool,
        quick: bool,
    ) -> Self {
        for path in sockets {
            let path = Arc::clone(path);
            std::thread::spawn(move || path.run(quick, |_| true));
        }
        Self {
            scheduler: ModeScheduler::new(if mirror {
                SchedulingMode::SelectiveReplication
            } else {
                SchedulingMode::Striping
            }),
            metrics: (0..sockets.len()).map(metric).collect(),
            health: HealthTracker::new(HealthConfig::default()),
            wire: vec![0; HEADER + CHUNK],
            sent: vec![0; sockets.len()],
            errors: vec![0; sockets.len()],
            skipped: vec![0; sockets.len()],
            recovery: Recovery::default(),
            delay: diagonal::Sender::default(),
            group: temporal::Group::default(),
            sockets: sockets.to_vec(),
            count,
            mirror,
            protect,
            light,
            balanced,
            quick,
            pushed: 0,
            finished: false,
        }
    }

    // The quick arms' single-datagram records leave on the first path.
    fn emit(&mut self, data: &[u8]) {
        match self.sockets[0].send(data) {
            Ok(0) => self.skipped[0] += 1,
            Ok(_) => self.sent[0] += 1,
            Err(_) => self.errors[0] += 1,
        }
    }

    /// One frame, numbered in the order pushed: `raw` is its size in the low
    /// 29 bits and, on the quick arms, the flags above.
    pub fn push(&mut self, raw: u32, frame: &[u8]) -> io::Result<()> {
        check(!self.finished)?;
        let size = (raw & SIZE) as usize;
        check((1..=MAX_FRAME).contains(&size) && frame.len() == size)?;
        let id = self.pushed;
        self.pushed += 1;
        let delayed = self.quick && raw & DELAYED != 0;
        let pause = self.quick && raw & PAUSE != 0;
        let independent = self.quick && raw & INDEPENDENT != 0;
        self.wire[..4].copy_from_slice(&(size as u32).to_be_bytes());
        self.wire[4..8].copy_from_slice(&id.to_be_bytes());
        if self.quick {
            let compact = delayed && !independent && size <= diagonal::MAX;
            self.sockets[0].remember(id, frame, independent, compact);
            let grouped = !independent && size <= temporal::MAX;
            if compact {
                if let Some(check) = self.group.flush(true) {
                    self.emit(&check);
                }
                for packet in self.delay.push(id, frame) {
                    self.emit(&packet);
                }
                for packet in delayed_packets(id, frame) {
                    self.emit(&packet);
                }
                return Ok(());
            }
            for packet in self.delay.finish() {
                self.emit(&packet);
            }
            if grouped {
                let parity = self.group.push(id, frame);
                self.emit(&parity);
            }
            if let Some(repair) = self.group.flush(!grouped || id + 1 == self.count) {
                self.emit(&repair);
            }
            if grouped {
                return Ok(());
            }
            if pause {
                self.sockets[0].cover_pause();
            }
        }
        if self.sockets.len() > 1 && !self.mirror {
            // Stop striping over an offline path. The surviving path must
            // carry entire access units until the other peer responds.
            for (metric, path) in self.metrics.iter_mut().zip(&self.sockets) {
                metric.state = if path.offline() {
                    PathState::Failed
                } else {
                    PathState::Healthy
                };
            }
        }
        // Spread large IDRs across part of a 60 Hz frame. Enqueuing a full
        // access unit in one burst can overflow both kernel receive queues —
        // and every queue on a link slower than the burst: so once the receiver
        // has seen a train arrive, spread over the time twice that rate needs.
        // The shaper then drains at its own pace and half the frame at most
        // waits there, while the receiver keeps measuring the link, not us.
        let start = Instant::now();
        let stride = if self.balanced {
            balanced_stride(size)
        } else {
            CHUNK
        };
        let boost = self.balanced
            && self
                .recovery
                .boosted(id, self.sockets.iter().map(|s| s.refreshes()).sum());
        let chunks = size.div_ceil(stride);
        let mut parity = if self.protect {
            fec::encode(frame, stride)
        } else {
            Vec::new()
        };
        // Avoid sending two full recovery shards for a tiny delta frame.
        // Single-parity groups keep the same wire indices and receiver.
        if self.light && chunks <= 7 && !(boost && chunks >= 3) {
            parity.truncate(1);
        }
        let total = chunks + parity.len();
        let kbps = self.link_kbps();
        let spread_us = if kbps > 0 {
            ((size as u64 + 41 * total as u64) * 4000 / kbps as u64).clamp(8_000, 150_000)
        } else {
            8_000
        };
        for (i, chunk) in frame
            .chunks(stride)
            .chain(parity.iter().map(Vec::as_slice))
            .enumerate()
        {
            if i > 0 && i % 8 == 0 {
                let due = Duration::from_micros((spread_us * i as u64 / total as u64) as u64);
                std::thread::sleep(due.saturating_sub(start.elapsed()));
            }
            let shard = if i < chunks {
                i
            } else {
                fec::FLAG | (i - chunks)
            };
            let shard = if self.balanced {
                shard | BALANCED
            } else {
                shard
            };
            self.wire[8..12].copy_from_slice(&(shard as u32).to_be_bytes());
            self.wire[HEADER..HEADER + chunk.len()].copy_from_slice(chunk);
            // Mirror assigns every access unit key-frame protection.
            let Some(plan) =
                self.scheduler
                    .decide(&self.metrics, TrafficClass::VideoKey, &self.health, 0)
            else {
                for count in &mut self.skipped {
                    *count += 1;
                }
                continue;
            };
            for path in std::iter::once(plan.primary).chain(plan.replicas) {
                let idx = usize::from(path.0);
                match self.sockets[idx].send(&self.wire[..HEADER + chunk.len()]) {
                    Ok(0) => self.skipped[idx] += 1,
                    Ok(_) => self.sent[idx] += 1,
                    Err(_) => self.errors[idx] += 1,
                }
            }
            // No route during handoff is transient. Drop the fragment and
            // continue with live frames rather than exiting or building lag.
        }
        Ok(())
    }

    /// Flushes the last parity, stops the paths and reports. Fails when
    /// nothing was ever sent; a second call is a no-op.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        for path in &self.sockets {
            path.stop();
        }
        eprintln!(
            "sent_packets={:?} send_errors={:?} offline_skipped={:?}",
            self.sent, self.errors, self.skipped
        );
        check(self.sent.iter().any(|&n| n > 0))
    }

    /// The rate the receiver last saw a packet train arrive at, the widest
    /// over the paths; 0 before the first one.
    pub fn link_kbps(&self) -> u32 {
        self.sockets
            .iter()
            .map(|s| s.link_kbps())
            .max()
            .unwrap_or(0)
    }

    /// Keyframe requests the viewer has sent so far.
    pub fn refreshes(&self) -> u64 {
        self.sockets.iter().map(|s| s.refreshes()).sum()
    }

    pub fn pushed(&self) -> u32 {
        self.pushed
    }
    pub fn sent(&self) -> &[u64] {
        &self.sent
    }
    pub fn errors(&self) -> &[u64] {
        &self.errors
    }
    pub fn skipped(&self) -> &[u64] {
        &self.skipped
    }
}

/// The worker's form: `count` frames as `size u32 ‖ data` from `input`.
pub fn send(
    sockets: &[Arc<Path>],
    count: u32,
    mirror: bool,
    protect: bool,
    light: bool,
    balanced: bool,
    quick: bool,
    input: &mut impl Read,
) -> io::Result<()> {
    let mut sender = Sender::new(sockets, count, mirror, protect, light, balanced, quick);
    let mut head = [0u8; 4];
    for _ in 0..count {
        input.read_exact(&mut head)?;
        let raw = u32::from_be_bytes(head);
        let size = (raw & SIZE) as usize;
        check((1..=MAX_FRAME).contains(&size))?;
        let mut frame = vec![0; size];
        input.read_exact(&mut frame)?;
        sender.push(raw, &frame)?;
    }
    sender.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Events;
    use std::net::UdpSocket;

    struct NoEvents;
    impl Events for NoEvents {}

    #[test]
    fn pushed_frames_arrive_whole_and_in_order_over_loopback() -> io::Result<()> {
        let bind = || UdpSocket::bind("127.0.0.1:0");
        let host = bind()?;
        let host_at = host.local_addr()?;
        let viewer = bind()?;
        let viewer_at = viewer.local_addr()?;
        let secret = [5u8; 32];
        let rx = Path::new(viewer, host_at, &secret, 0, false)?;
        let tx = Path::new(host, viewer_at, &secret, 0, true)?;
        // A keyframe-sized frame (six shards), a delta (one), a tiny one (one).
        let frames: Vec<Vec<u8>> = vec![vec![1; CHUNK * 5 + 17], vec![2; 900], vec![3; 61]];
        let received = std::thread::spawn(move || {
            let mut out = Vec::new();
            let stats = crate::video::receive(vec![rx], 3, &mut out, &mut NoEvents).unwrap();
            (stats.completed, out)
        });
        std::thread::sleep(Duration::from_millis(30));
        let paths = vec![Arc::new(tx)];
        let mut sender = Sender::new(&paths, 3, false, false, false, false, false);
        for frame in &frames {
            sender.push(frame.len() as u32, frame)?;
        }
        let (completed, out) = received.join().unwrap();
        sender.finish()?;
        assert_eq!((completed, sender.pushed()), (3, 3));
        assert_eq!(sender.sent(), &[8u64][..]);
        let mut offset = 0;
        for (id, frame) in frames.iter().enumerate() {
            let id = id as u32;
            assert_eq!(&out[offset..offset + 4], &id.to_be_bytes());
            assert_eq!(
                &out[offset + 4..offset + 8],
                &(frame.len() as u32).to_be_bytes()
            );
            assert_eq!(&out[offset + 8..offset + 8 + frame.len()], frame);
            offset += 8 + frame.len();
        }
        Ok(())
    }
}
