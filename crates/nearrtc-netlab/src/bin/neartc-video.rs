//! Lab transport for encrypted H.264 access units. The first 32 stdin bytes
//! supply a fresh per-session transport secret on both ends.
#![forbid(unsafe_code)]
#[path = "video/diagonal.rs"]
mod diagonal;
#[path = "video/fec.rs"]
mod fec;
#[path = "video/path.rs"]
mod path;
#[path = "video/replay.rs"]
mod replay;
#[path = "video/temporal.rs"]
mod temporal;
use nearrtc_core::{PathId, PathKind, PathMetrics, PathState, TrafficClass};
use nearrtc_scheduler::{HealthConfig, HealthTracker, ModeScheduler, SchedulingMode};
use path::Path;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const CHUNK: usize = 1147; // 12-byte fragment header + 41-byte authenticated envelope
const HEADER: usize = 12;
const MAX_FRAME: usize = 2 * 1024 * 1024;
const WINDOW: u32 = 4;
// A quiet UDP socket is not an end-of-stream marker. Keep the session
// available through a mobile outage, with a bounded wait if the sender exits.
const MEDIA_IDLE: Duration = Duration::from_secs(150);

fn check(valid: bool) -> io::Result<()> {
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
struct Lab {
    predict: bool,
    one_id: bool,
    parallel: bool,
    check_delay: usize,
}
static LAB: std::sync::OnceLock<Lab> = std::sync::OnceLock::new();
fn lab() -> &'static Lab {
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
        };
        eprintln!(
            "lab predict={} one_id={} parallel={} check_delay={}",
            lab.predict, lab.one_id, lab.parallel, lab.check_delay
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
const BALANCED: usize = 1 << 30;
fn balanced_stride(size: usize) -> usize {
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

fn delayed_packets(id: u32, frame: &[u8]) -> Vec<Vec<u8>> {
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

fn send(
    sockets: &[Arc<Path>],
    count: u32,
    mirror: bool,
    protect: bool,
    light: bool,
    balanced: bool,
    quick: bool,
) -> io::Result<()> {
    for path in sockets {
        let path = Arc::clone(path);
        std::thread::spawn(move || path.run(quick, |_| true));
    }
    let mut input = io::stdin().lock();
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

struct Frame {
    stride: usize,
    data: Vec<u8>,
    seen: Vec<bool>,
    remaining: usize,
    parity: BTreeMap<usize, [Vec<u8>; 2]>,
}

#[derive(Default)]
struct Receiver {
    motion: bool,
    delayed: bool,
    diagonal: diagonal::Decoder,
    gap: Option<(u32, Instant)>,
    temporal: temporal::History,
    frames: BTreeMap<u32, Frame>,
    next: u32,
    completed: u32,
    duplicates: u64,
    repaired: usize,
}

impl Receiver {
    fn ingest(&mut self, wire: &[u8], count: u32, output: &mut impl Write) -> io::Result<()> {
        if wire.len() <= HEADER || wire.len() > HEADER + CHUNK {
            return Ok(());
        }
        let field = |i| u32::from_be_bytes(wire[i..i + 4].try_into().unwrap());
        let size = field(0) as usize;
        let id = field(4);
        let index = field(8) as usize;
        if id >= count || size == 0 || size > MAX_FRAME {
            return Ok(());
        }
        if index & diagonal::FLAG != 0 {
            if let Some((lost, data)) =
                self.diagonal
                    .observe(id, index, size, &wire[HEADER..], self.next, &self.frames)
            {
                self.frames.insert(
                    lost,
                    Frame {
                        stride: data.len(),
                        data,
                        remaining: 0,
                        seen: vec![true],
                        parity: BTreeMap::new(),
                    },
                );
                self.repaired += 1;
                self.flush_until(self.next, output)?;
            }
            return Ok(());
        }
        if index as u32 & temporal::DATA != 0 {
            if wire.len() != HEADER + size || size > CHUNK {
                return Ok(());
            }
            self.temporal.motion = self.motion;
            let recovered = self.temporal.observe(id, index as u32, &wire[HEADER..]);
            if index as u32 == temporal::DATA && size <= temporal::MAX {
                let mut intact = wire.to_vec();
                intact[8..12].fill(0);
                self.ingest(&intact, count, output)?;
            }
            if let Some(packet) = recovered {
                self.repaired += 1;
                self.ingest(&packet, count, output)?;
            }
            return Ok(());
        }
        let stride = if index & BALANCED != 0 {
            balanced_stride(size)
        } else {
            CHUNK
        };
        let index = index & !BALANCED;
        let parts = size.div_ceil(stride);
        let parity = index & fec::FLAG != 0;
        let index = index & !fec::FLAG;
        let group = if parity {
            index / 2
        } else {
            index % fec::groups(parts)
        };
        if (parity && group >= fec::groups(parts)) || (!parity && index >= parts) {
            return Ok(());
        }
        let start = if parity { 0 } else { index * stride };
        let end = (start + stride).min(size);
        if wire.len() != HEADER + end - start {
            return Ok(());
        }
        if id < self.next {
            self.duplicates += 1;
            return Ok(());
        }
        // Keep the decoder chain intact for one bounded round trip.
        let limit = if self.motion
            && !self
                .gap
                .is_some_and(|(n, t)| n == self.next && t.elapsed() >= replay::WAIT)
        {
            replay::WINDOW
        } else {
            WINDOW
        };
        // After a full blackout there is no partial frame to wait for.
        // Skip the empty window so the first fresh IDR plays immediately.
        if self.frames.is_empty() && id.saturating_sub(self.next) >= limit {
            self.next = id;
        }
        self.flush_until(id.saturating_sub(limit - 1), output)?;
        let frame = self.frames.entry(id).or_insert_with(|| Frame {
            data: vec![0; size],
            stride,
            seen: vec![false; parts],
            remaining: size,
            parity: BTreeMap::new(),
        });
        if frame.data.len() != size || frame.stride != stride {
            return Ok(());
        }
        if parity {
            let slot = &mut frame.parity.entry(group).or_default()[index % 2];
            if slot.is_empty() {
                *slot = wire[HEADER..].to_vec();
            }
        } else {
            if frame.seen[index] {
                self.duplicates += 1;
                return Ok(());
            }
            frame.seen[index] = true;
            frame.data[start..end].copy_from_slice(&wire[HEADER..]);
            frame.remaining -= end - start;
        }
        if frame.remaining > 0 && !frame.parity.is_empty() {
            self.repaired += fec::repair(frame, group);
        }
        self.flush_until(self.next, output)
    }

    fn missing(&mut self, now: Instant) -> Option<(u32, u8, u16)> {
        let start = self.next;
        let last = self.frames.last_key_value().map(|(&n, _)| n)?;
        if !self.motion || last <= start {
            return None;
        }
        if self.gap.is_none_or(|(n, _)| n != start) {
            self.gap = Some((start, now));
        }
        // Missing data within a fragmented picture can be named as soon as
        // the next record arrives. Whole pictures may still have XOR in flight.
        let fragments = self.frames.get(&start).map(|f| {
            f.seen.iter().take(16).enumerate().fold(
                0u16,
                |mask, (i, &seen)| if seen { mask } else { mask | (1 << i) },
            )
        });
        if self.delayed && last - start < if lab().one_id { 1 } else { 2 } {
            return None;
        }
        if !self.delayed && fragments.is_none() && last - start < WINDOW {
            return None;
        }
        let mut mask = 0u8;
        for i in 0..(last - start).min(5) {
            if self
                .frames
                .get(&(start + i))
                .is_none_or(|f| f.remaining != 0)
            {
                mask |= 1 << i;
            }
        }
        Some((start, mask, fragments.unwrap_or(u16::MAX)))
    }

    // Experiment (`parallel`): the first hole beyond the five-record mask whose
    // absence a later complete record already proves, with a mask of the
    // incomplete records that follow it. Requesting it now lets two nearby
    // losses share one round trip; `pending` still deduplicates.
    fn second_hole(&self, start: u32) -> Option<(u32, u8)> {
        let last = *self.frames.keys().next_back()?;
        let incomplete = |id: u32| self.frames.get(&id).is_none_or(|f| f.remaining != 0);
        let id = (start + 5..=last).find(|&id| incomplete(id))?;
        if !(id + 1..=last).any(|later| !incomplete(later)) {
            return None;
        }
        let mask = (0..5u32)
            .filter(|&k| id + k <= last && incomplete(id + k))
            .fold(0u8, |mask, k| mask | (1 << k));
        Some((id, mask))
    }

    // Skip holes outside the bounded reorder window. Never emit partial frames.
    fn flush_until(&mut self, before: u32, output: &mut impl Write) -> io::Result<()> {
        loop {
            if !self
                .frames
                .get(&self.next)
                .is_some_and(|frame| frame.remaining == 0)
            {
                if self.next >= before {
                    return Ok(());
                }
                self.frames.remove(&self.next);
                self.next = self
                    .frames
                    .keys()
                    .next()
                    .copied()
                    .unwrap_or(before)
                    .min(before);
                continue;
            }
            let frame = self.frames.remove(&self.next).unwrap();
            if self.delayed {
                self.diagonal.keep(self.next, &frame.data);
            }
            output.write_all(&self.next.to_be_bytes())?;
            output.write_all(&(frame.data.len() as u32).to_be_bytes())?;
            output.write_all(&frame.data)?;
            output.flush()?;
            self.next += 1;
            self.completed += 1;
        }
    }
}

fn receive(sockets: Vec<Arc<Path>>, count: u32) -> io::Result<()> {
    let mut packets = vec![0u64; sockets.len()];
    let (tx, rx) = mpsc::sync_channel(1024);
    for (index, socket) in sockets.iter().enumerate() {
        let socket = Arc::clone(socket);
        let tx = tx.clone();
        std::thread::spawn(move || {
            socket.run(false, |data| tx.send((index, data.to_vec())).is_ok())
        });
    }
    drop(tx);
    let mut state = Receiver::default();
    let mut next_refresh = Instant::now();
    let mut output = io::stdout().lock();
    eprintln!("ready");
    while state.next < count {
        let Ok((index, wire)) = rx.recv_timeout(MEDIA_IDLE) else {
            break;
        };
        packets[index] += 1;
        let before = state.repaired;
        let skipped = state.next - state.completed;
        state.motion = sockets[index].motion_replay();
        state.delayed = sockets[index].delayed();
        state.ingest(&wire, count, &mut output)?;
        sockets[index].delivered(state.next);
        if let Some((start, mask, fragments)) = state.missing(Instant::now()) {
            sockets[index].request_replay(start, mask, fragments);
            if lab().parallel {
                if let Some((hole, flags)) = state.second_hole(start) {
                    sockets[index].request_replay_now(hole, flags);
                }
            }
        }
        // A lost fragment need not silence the socket. Signal a broken
        // reference chain even while later delta frames keep arriving.
        if state.next - state.completed > skipped && Instant::now() >= next_refresh {
            sockets[index].refresh();
            next_refresh = Instant::now() + Duration::from_millis(250);
        }
        if state.repaired > before {
            eprintln!("repaired={}", state.repaired - before);
        }
    }
    state.flush_until(count, &mut output)?;
    eprintln!(
        "received_packets={packets:?} complete_frames={} missing={} duplicate_or_stale={}",
        state.completed,
        count - state.completed,
        state.duplicates
    );
    check(state.completed > 0)
}

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut role = args.next().unwrap_or_default();
    let count = args.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let endpoints: Vec<SocketAddr> = args
        .map(|s| s.parse())
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    check((1..=1_000_000).contains(&count) && matches!(endpoints.len(), 2 | 4))?;
    lab();
    let mut secret = [0u8; 32];
    io::stdin().read_exact(&mut secret)?;
    let managed = role == "recv-managed";
    if managed {
        role = "recv".into();
    }
    let mut sockets = Vec::new();
    for pair in endpoints.as_chunks::<2>().0 {
        let socket = UdpSocket::bind(pair[0])?;
        if role == "recv" {
            // A large IDR may be several hundred datagrams. Allow for skb
            // overhead and a scheduling pause without changing host sysctls.
            let options = socket2::SockRef::from(&socket);
            options.set_recv_buffer_size(2 * 1024 * 1024)?;
            eprintln!("udp_rcvbuf={}", options.recv_buffer_size()?);
        }
        sockets.push(Path::new(
            socket,
            pair[1],
            &secret,
            sockets.len() as u8,
            role != "recv",
        )?);
    }
    let replay = role == "protect-replay";
    let quick = role == "protect-quick" || replay;
    if role == "protect-auto" || quick {
        check(sockets.len() == 1)?;
        sockets[0].enable_repair();
        if replay {
            sockets[0].enable_replay();
        }
        role = "protect-balanced".into();
    }
    if managed {
        let paths = sockets.clone();
        // EOF still terminates the transport on a supervisor crash.
        std::thread::spawn(move || {
            let mut input = io::stdin().lock();
            let mut id = [0; 4];
            while input.read_exact(&mut id).is_ok() {
                for path in &paths {
                    path.set_hold(u32::from_be_bytes(id));
                }
            }
            std::process::exit(0);
        });
    }
    match role.as_str() {
        "recv" => receive(sockets, count),
        "stripe" | "mirror" | "protect" | "protect-light" | "protect-balanced" => send(
            &sockets,
            count,
            role == "mirror",
            matches!(
                role.as_str(),
                "protect" | "protect-light" | "protect-balanced"
            ),
            matches!(role.as_str(), "protect-light" | "protect-balanced"),
            role == "protect-balanced",
            quick,
        ),
        _ => check(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(id: u32, size: usize, index: usize) -> Vec<u8> {
        let mut wire = Vec::new();
        wire.extend_from_slice(&(size as u32).to_be_bytes());
        wire.extend_from_slice(&id.to_be_bytes());
        wire.extend_from_slice(&(index as u32).to_be_bytes());
        wire.extend(vec![index as u8; CHUNK.min(size - index * CHUNK)]);
        wire
    }

    #[test]
    fn repair_erasures_with_padding_reordering_and_missing_parity() {
        for size in [71, CHUNK, CHUNK * 5 + 17, CHUNK * 29 + 1] {
            let data: Vec<_> = (0..size).map(|i| (i * 31 + i / 257) as u8).collect();
            let encoded = fec::encode(&data, CHUNK);
            let parts = size.div_ceil(CHUNK);
            let g = fec::groups(parts);
            for (lost, parity) in [
                (vec![0], vec![0]),
                (vec![parts - 1], vec![1]),
                (vec![0, g], vec![]),
                (vec![0, 1, 2], vec![]),
            ] {
                let mut r = Receiver::default();
                let mut output = vec![];
                let messages = encoded
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !parity.contains(&(i % 2)))
                    .map(|(i, shard)| (fec::FLAG + i, shard.as_slice()))
                    .chain(
                        data.chunks(CHUNK)
                            .enumerate()
                            .filter(|(i, _)| !lost.contains(i)),
                    );
                for (i, chunk) in messages {
                    let mut p = packet(0, size, 0);
                    p.truncate(8);
                    p.extend_from_slice(&(i as u32).to_be_bytes());
                    p.extend_from_slice(chunk);
                    r.ingest(&p, 1, &mut output).unwrap();
                }
                if lost.len() == 3 && g == 1 && parts > 2 {
                    assert!(output.is_empty());
                } else {
                    assert_eq!(output.len(), size + 8);
                    assert!(output[8..] == data);
                }
            }
        }
    }

    #[test]
    fn lost_temporal_picture_is_reassembled_in_order_even_with_repeats() {
        let mut g = temporal::Group::default();
        let mut packets = Vec::new();
        let mut expected = Vec::new();
        for i in 0u32..WINDOW {
            let data = vec![i as u8; 160 + i as usize];
            packets.push(g.push(i, &data));
            expected.extend_from_slice(&i.to_be_bytes());
            expected.extend_from_slice(&(data.len() as u32).to_be_bytes());
            expected.extend_from_slice(&data);
        }
        let check = g.flush(false).unwrap();
        for lost in 0..WINDOW as usize {
            let mut r = Receiver::default();
            let mut out = Vec::new();
            for (i, packet) in packets.iter().enumerate() {
                if i != lost {
                    r.ingest(packet, WINDOW, &mut out).unwrap();
                }
            }
            assert_eq!(r.next, lost as u32);
            r.ingest(&check, WINDOW, &mut out).unwrap();
            r.ingest(&packets[lost], WINDOW, &mut out).unwrap();
            r.ingest(&check, WINDOW, &mut out).unwrap();
            assert_eq!(r.completed, WINDOW);
            assert_eq!(r.repaired, 1);
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn balanced_repair_survives_one_missing_piece() {
        for size in [1, 161, 225, 505, 960, CHUNK, CHUNK + 1, 2799, 7501, 17410] {
            let stride = balanced_stride(size);
            assert!((1..=CHUNK).contains(&stride));
            let data: Vec<_> = (0..size).map(|i| (i * 11) as u8).collect();
            let parity = fec::encode(&data, stride);
            for lost in 0..size.div_ceil(stride) {
                let mut r = Receiver::default();
                let mut out = Vec::new();
                let messages = data
                    .chunks(stride)
                    .enumerate()
                    .filter(|(i, _)| *i != lost)
                    .chain(
                        parity
                            .iter()
                            .enumerate()
                            .step_by(2)
                            .map(|(i, p)| (fec::FLAG | i, p.as_slice())),
                    );
                for (i, chunk) in messages {
                    let mut wire = packet(0, size, 0);
                    wire.truncate(8);
                    wire.extend_from_slice(&((i | BALANCED) as u32).to_be_bytes());
                    wire.extend_from_slice(chunk);
                    r.ingest(&wire, 1, &mut out).unwrap();
                }
                assert_eq!(r.repaired, 1);
                assert_eq!(&out[8..], data.as_slice());
            }
        }
        assert_eq!(balanced_stride(960), 320);
    }

    #[test]
    fn mixed_stride_does_not_corrupt_reassembly() {
        let mut r = Receiver::default();
        let mut out = vec![];
        r.ingest(&packet(0, 1500, 0), 1, &mut out).unwrap();
        let mut p = packet(0, 1500, 0);
        p.truncate(8);
        p.extend_from_slice(&((BALANCED | 3) as u32).to_be_bytes());
        p.extend(vec![99; 375]);
        r.ingest(&p, 1, &mut out).unwrap();
        assert!(out.is_empty());
        r.ingest(&packet(0, 1500, 1), 1, &mut out).unwrap();
        assert_eq!(&out[8 + CHUNK..], vec![1; 1500 - CHUNK]);
    }

    #[test]
    fn repair_boost_ends_and_can_rearm() {
        let mut r = Recovery::default();
        assert!(!r.boosted(2, 0));
        assert!(r.boosted(3, 1));
        assert!(r.boosted(10, 1));
        assert!(!r.boosted(11, 1));
        assert!(r.boosted(12, 2));
        assert!(r.boosted(19, 3));
        assert!(r.boosted(26, 3));
        assert!(!r.boosted(27, 3));
    }

    #[test]
    fn reorders_frames_and_fragments_without_double_delivery() {
        let mut r = Receiver::default();
        let mut out = Vec::new();
        let size = CHUNK + 1;
        for p in [
            packet(1, 1, 0),
            packet(0, size, 1),
            packet(0, size, 1),
            packet(0, size, 0),
            packet(0, size, 0),
        ] {
            r.ingest(&p, 2, &mut out).unwrap();
        }
        assert_eq!(r.completed, 2);
        assert_eq!(r.duplicates, 2);
        assert_eq!(out.len(), 16 + size + 1);
        assert_eq!(out[8 + CHUNK], 1);
        assert_eq!(&out[8 + size..12 + size], &1u32.to_be_bytes());
    }

    #[test]
    fn first_complete_frame_after_a_blackout_plays_immediately() {
        let mut r = Receiver::default();
        let mut out = Vec::new();
        for id in [0, 50, 49] {
            r.ingest(&packet(id, 1, 0), 60, &mut out).unwrap();
        }
        assert_eq!(r.completed, 2);
        assert_eq!(r.duplicates, 1);
        assert_eq!(r.next, 51);
        assert!(r.frames.is_empty());
    }

    #[test]
    fn missing_fragment_skips_only_expired_frames() {
        let mut r = Receiver::default();
        let mut out = Vec::new();
        r.ingest(&packet(0, CHUNK + 1, 0), 6, &mut out).unwrap();
        for id in 1..WINDOW {
            r.ingest(&packet(id, 1, 0), 6, &mut out).unwrap();
            assert!(out.is_empty());
        }
        r.ingest(&packet(WINDOW, 1, 0), 6, &mut out).unwrap();
        assert_eq!(r.completed, WINDOW);
        assert_eq!(u32::from_be_bytes(out[..4].try_into().unwrap()), 1);
        assert!(r.frames.is_empty());
    }

    #[test]
    fn rejects_bad_sizes_ids_and_inconsistent_fragments() {
        let mut r = Receiver::default();
        let mut out = Vec::new();
        for p in [
            vec![0; HEADER],
            packet(6, 1, 0),
            packet(0, MAX_FRAME + 1, 0),
            packet(0, 2, 0)[..HEADER + 1].to_vec(),
        ] {
            r.ingest(&p, 6, &mut out).unwrap();
        }
        assert!(r.frames.is_empty());
        r.ingest(&packet(0, CHUNK + 2, 0), 6, &mut out).unwrap();
        r.ingest(&packet(0, CHUNK + 1, 1), 6, &mut out).unwrap();
        r.flush_until(6, &mut out).unwrap();
        assert!(out.is_empty());
    }
}
