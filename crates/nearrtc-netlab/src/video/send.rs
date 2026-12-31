//! Sender: fragments, parity and pacing for one access unit stream.
use super::{
    check, metric, balanced_stride, diagonal, fec, temporal, Recovery, BALANCED, CHUNK, HEADER, MAX_FRAME,
    Path,
};
use nearrtc_core::{PathState, TrafficClass};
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
    for path in sockets {
        let path = Arc::clone(path);
        std::thread::spawn(move || path.run(quick, |_| true));
    }
    let mut scheduler = ModeScheduler::new(if mirror {
        SchedulingMode::SelectiveReplication
    } else {
        SchedulingMode::Striping
    });
    let mut metrics: Vec<_> = (0..sockets.len()).map(metric).collect();
    let health = HealthTracker::new(HealthConfig::default());
    let mut wire = [0u8; HEADER + CHUNK];
    let mut sent = vec![0u64; sockets.len()];
    let mut errors = vec![0u64; sockets.len()];
    let mut skipped = vec![0u64; sockets.len()];
    let mut recovery = Recovery::default();
    let mut delay = diagonal::Sender::default();
    let mut group = temporal::Group::default();
    for id in 0..count {
        input.read_exact(&mut wire[..4])?;
        // These supervisor flags are local. Never put them into media lengths.
        let raw = u32::from_be_bytes(wire[..4].try_into().unwrap());
        let delayed = quick && raw & (1 << 29) != 0;
        let pause = quick && raw & (1 << 31) != 0;
        let independent = quick && raw & (1 << 30) != 0;
        if quick {
            wire[..4].copy_from_slice(&(raw & 0x1fff_ffff).to_be_bytes());
        }
        let size = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
        check((1..=MAX_FRAME).contains(&size))?;
        wire[4..8].copy_from_slice(&id.to_be_bytes());
        let mut frame = vec![0; size];
        input.read_exact(&mut frame)?;
        if quick {
            let compact = delayed && !independent && size <= diagonal::MAX;
            sockets[0].remember(id, &frame, independent, compact);
            let grouped = !independent && size <= temporal::MAX;
            let mut emit = |data: &[u8]| match sockets[0].send(data) {
                Ok(0) => skipped[0] += 1,
                Ok(_) => sent[0] += 1,
                Err(_) => errors[0] += 1,
            };
            if compact {
                if let Some(check) = group.flush(true) {
                    emit(&check);
                }
                for packet in delay.push(id, &frame) {
                    emit(&packet);
                }
                for packet in delayed_packets(id, &frame) {
                    emit(&packet);
                }
                continue;
            }
            for packet in delay.finish() {
                emit(&packet);
            }
            if grouped {
                emit(&group.push(id, &frame));
            }
            if let Some(repair) = group.flush(!grouped || id + 1 == count) {
                emit(&repair);
            }
            if grouped {
                continue;
            }
            if pause {
                sockets[0].cover_pause();
            }
        }
        if sockets.len() > 1 && !mirror {
            // Stop striping over an offline path. The surviving path must
            // carry entire access units until the other peer responds.
            for (metric, path) in metrics.iter_mut().zip(sockets) {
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
        let stride = if balanced {
            balanced_stride(size)
        } else {
            CHUNK
        };
        let boost = balanced && recovery.boosted(id, sockets.iter().map(|s| s.refreshes()).sum());
        let chunks = size.div_ceil(stride);
        let mut parity = if protect {
            fec::encode(&frame, stride)
        } else {
            Vec::new()
        };
        // Avoid sending two full recovery shards for a tiny delta frame.
        // Single-parity groups keep the same wire indices and receiver.
        if light && chunks <= 7 && !(boost && chunks >= 3) {
            parity.truncate(1);
        }
        let total = chunks + parity.len();
        let mut kbps = 0;
        for path in sockets.iter() {
            kbps = kbps.max(path.link_kbps());
        }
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
            let shard = if balanced { shard | BALANCED } else { shard };
            wire[8..12].copy_from_slice(&(shard as u32).to_be_bytes());
            wire[HEADER..HEADER + chunk.len()].copy_from_slice(chunk);
            // Mirror assigns every access unit key-frame protection.
            let Some(plan) = scheduler.decide(&metrics, TrafficClass::VideoKey, &health, 0) else {
                for count in &mut skipped {
                    *count += 1;
                }
                continue;
            };
            for path in std::iter::once(plan.primary).chain(plan.replicas) {
                let idx = usize::from(path.0);
                match sockets[idx].send(&wire[..HEADER + chunk.len()]) {
                    Ok(0) => skipped[idx] += 1,
                    Ok(_) => sent[idx] += 1,
                    Err(_) => errors[idx] += 1,
                }
            }
            // No route during handoff is transient. Drop the fragment and
            // continue with live frames rather than exiting or building lag.
        }
    }
    eprintln!("sent_packets={sent:?} send_errors={errors:?} offline_skipped={skipped:?}");
    check(sent.iter().any(|&n| n > 0))
}
