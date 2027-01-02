//! In-order reassembly of access units from the authenticated media path.
use super::{
    balanced_stride, diagonal, fec, lab, replay, temporal, Frame, Path, BALANCED, CHUNK, HEADER,
    MAX_FRAME, MEDIA_IDLE, WINDOW,
};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Receiver {
    pub(super) motion: bool,
    pub(super) delayed: bool,
    pub(super) diagonal: diagonal::Decoder,
    pub(super) gap: Option<(u32, Instant)>,
    /// How long a hole at `next` is kept for the replay before the records
    /// after it go on; `None` is the shipped budget, [`replay::WAIT`].
    pub(super) hold: Option<Duration>,
    /// Records a hole may hold back: `None` is the shipped [`replay::WINDOW`].
    pub(super) window: Option<u32>,
    /// The record whose missing shard this packet filled: a repair answering
    /// a request is a round trip.
    pub(super) arrived: Option<u32>,
    /// Outstanding requests with the time each went out, oldest first.
    pub(super) probes: VecDeque<(u32, Instant)>,
    /// The last request for the current hole and when it went out.
    pub(super) last_ask: Option<(u32, Instant)>,
    /// When a shard last arrived for the hole itself.
    pub(super) progress: Option<(u32, Instant)>,
    pub(super) temporal: temporal::History,
    pub(super) frames: BTreeMap<u32, Frame>,
    pub(super) next: u32,
    pub(super) completed: u32,
    pub(super) duplicates: u64,
    pub(super) repaired: usize,
}

/// The conceal policy's wait for a missing record: about one and a half round
/// trips on the impaired profiles, so a replay that is coming still lands.
pub(super) const CONCEAL_WAIT: Duration = Duration::from_millis(120);

impl Receiver {
    pub(super) fn ingest(
        &mut self,
        wire: &[u8],
        count: u32,
        output: &mut impl Write,
    ) -> io::Result<()> {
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
            if let Some((lost, data)) = self.diagonal.observe(
                id,
                index,
                size,
                &wire[HEADER..],
                self.next,
                self.window.unwrap_or(replay::WINDOW),
                &self.frames,
            ) {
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
        let wait = self.hold.unwrap_or(replay::WAIT);
        let limit = if self.motion
            && !self
                .gap
                .is_some_and(|(n, t)| n == self.next && t.elapsed() >= wait)
        {
            self.window.unwrap_or(replay::WINDOW)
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
            self.arrived = Some(id);
            frame.data[start..end].copy_from_slice(&wire[HEADER..]);
            frame.remaining -= end - start;
        }
        if frame.remaining > 0 && !frame.parity.is_empty() {
            self.repaired += fec::repair(frame, group);
        }
        self.flush_until(self.next, output)
    }

    pub(super) fn missing(&mut self, now: Instant) -> Option<(u32, u8, replay::Shards)> {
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
        // A bit set is a shard not seen; 128 covers most of a keyframe's shards.
        let fragments = self.frames.get(&start).map(|f| {
            f.seen.iter().take(128).enumerate().fold(
                0,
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
            // The hole itself, and a picture behind it with no shard at all. One
            // still arriving is not asked for: whole pictures were re-sent for
            // it (50 datagrams a request, and the burst made new holes); it
            // becomes the first hole, with its shard map, once this one is done.
            if i == 0 || !self.frames.contains_key(&(start + i)) {
                mask |= 1 << i;
            }
        }
        Some((start, mask, fragments.unwrap_or(replay::Shards::MAX)))
    }

    // A request went out for `id`: its answer times the round trip. A re-ask
    // keeps the first ask's clock — the repair that answers either one left
    // after the first, and resetting made every long round trip read as the
    // re-ask interval (240 ms read as 86). Old holes retire.
    fn asked(&mut self, id: u32, now: Instant) {
        self.probes
            .retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(2));
        if self.probes.iter().any(|(n, _)| *n == id) {
            return;
        }
        if self.probes.len() == 16 {
            self.probes.pop_front();
        }
        self.probes.push_back((id, now));
    }

    // The request that the shard of `id` answers, when one is outstanding.
    fn answered(&mut self, id: u32) -> Option<Instant> {
        let i = self.probes.iter().position(|(n, _)| *n == id)?;
        self.probes.remove(i).map(|(_, at)| at)
    }

    // The hole's progress since its last request, when there was one: a
    // repair that partly arrived, so what is still missing is known and the
    // rest of that repair is not coming.
    fn progressed_since_ask(&self, hole: u32) -> Option<Instant> {
        let (_, asked) = self.last_ask?;
        let (id, at) = self.progress?;
        (id == hole && at > asked).then_some(at)
    }

    // Experiment (`parallel`): the first hole beyond the five-record mask whose
    // absence a later complete record already proves, with a mask of the
    // incomplete records that follow it. Requesting it now lets two nearby
    // losses share one round trip; `pending` still deduplicates.
    pub(super) fn second_hole(&self, start: u32) -> Option<(u32, u8)> {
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
    pub(super) fn flush_until(&mut self, before: u32, output: &mut impl Write) -> io::Result<()> {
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

/// What one receiver run saw. `missing` counts the records the sender
/// numbered up to `count` that never completed in order; `srtt` is the
/// widest smoothed round trip over the paths, zero if no repair answered.
#[derive(Default)]
pub struct Stats {
    pub packets: Vec<u64>,
    pub completed: u32,
    pub missing: u32,
    pub duplicates: u64,
    pub repaired: usize,
    pub srtt: Duration,
}

/// What the receiver reports while it runs. The desktop worker prints; an
/// in-process viewer also asks to halt between packets.
pub trait Events {
    fn ready(&mut self) {}
    fn note(&mut self, _message: &str) {}
    fn halt(&self) -> bool {
        false
    }
}

// Short waits so a halt is noticed; the idle budget is the same.
const TICK: Duration = Duration::from_millis(200);

/// Runs the receiver until `count` records are complete, the socket stays
/// quiet for [`super::MEDIA_IDLE`] or `events` halts. Complete access units
/// leave through `output` as `num u32 ‖ size u32 ‖ data`.
pub fn receive<W: Write>(
    sockets: Vec<Arc<Path>>,
    count: u32,
    mut output: W,
    events: &mut dyn Events,
) -> io::Result<Stats> {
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
    let mut quiet = Instant::now();
    events.ready();
    while state.next < count {
        let (index, wire) = match rx.recv_timeout(TICK) {
            Ok(packet) => packet,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if events.halt() || quiet.elapsed() >= MEDIA_IDLE {
                    break;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        quiet = Instant::now();
        packets[index] += 1;
        let before = state.repaired;
        let skipped = state.next - state.completed;
        // The record at the head before this packet, for the give-up note.
        let head = state.next;
        // Until the viewer has delivered a frame it has not named its arm. A
        // cold start is treated as the replay arm: the first keyframe's
        // records are held for the whole wait and its missing shards asked
        // for, instead of falling through four records and waiting for the
        // next keyframe to arrive whole — on a long or lossy path that was a
        // give-up every four records until one did.
        state.motion = sockets[index].motion_replay() || sockets[index].unindicated();
        state.delayed = sockets[index].delayed();
        let (hold, conceal) = sockets[index].waits();
        let concealing = sockets[index].conceal();
        state.hold = Some(if concealing { conceal } else { hold });
        state.window = Some(replay::window(hold));
        state.arrived = None;
        state.ingest(&wire, count, &mut output)?;
        sockets[index].delivered(state.next);
        // A shard that fills a requested hole has made the round trip.
        if let Some(id) = state.arrived {
            if let Some(at) = state.answered(id) {
                sockets[index].sample_rtt(at.elapsed());
            }
            // A shard for the hole itself is progress: what is still
            // missing is known now, and the rest of that repair is not coming.
            if id == state.next {
                state.progress = Some((id, Instant::now()));
            }
        }
        let now = Instant::now();
        if let Some((start, mask, fragments)) = state.missing(now) {
            let progressed = state.progressed_since_ask(start);
            let due = match state.last_ask {
                Some((id, at)) if id == start => match progressed {
                    Some(at) => now.duration_since(at) >= replay::PROGRESS_GAP,
                    None => now.duration_since(at) >= sockets[index].retry(),
                },
                _ => true,
            };
            if due {
                let again = match state.last_ask {
                    Some((id, _)) if id == start => {
                        if progressed.is_some() {
                            " rest"
                        } else {
                            " again"
                        }
                    }
                    _ => "",
                };
                let sent = if progressed.is_some() {
                    sockets[index].request_replay_after_progress(start, mask, fragments)
                } else {
                    sockets[index].request_replay(start, mask, fragments)
                };
                if sent {
                    state.asked(start, now);
                    state.last_ask = Some((start, now));
                    events.note(&format!("ask={start}{again}"));
                }
            }
            if lab().parallel {
                if let Some((hole, flags)) = state.second_hole(start) {
                    if sockets[index].request_replay_now(hole, flags) {
                        state.asked(hole, now);
                    }
                }
            }
        }
        // A lost fragment need not silence the socket. Signal a broken
        // reference chain even while later delta frames keep arriving.
        if state.next - state.completed > skipped {
            events.note(&format!("gaveup={head}"));
            if now >= next_refresh {
                sockets[index].refresh();
                next_refresh = now
                    + (sockets[index].srtt() + Duration::from_millis(150))
                        .max(Duration::from_millis(250));
            }
        }
        if state.repaired > before {
            events.note(&format!("repaired={}", state.repaired - before));
        }
    }
    state.flush_until(count, &mut output)?;
    Ok(Stats {
        packets,
        completed: state.completed,
        missing: count - state.completed,
        duplicates: state.duplicates,
        repaired: state.repaired,
        srtt: sockets.iter().map(|s| s.srtt()).max().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Recovery;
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
    fn a_request_names_the_hole_and_wholly_missing_pictures_not_ones_still_arriving() {
        let mut r = Receiver {
            motion: true,
            ..Receiver::default()
        };
        let mut out = Vec::new();
        // Record 1 never came, 2 is half here, 3 is whole, 4 never came, 5 is whole.
        for (id, size) in [(0, 1), (2, CHUNK + 1), (3, 1), (5, 1)] {
            r.ingest(&packet(id, size, 0), 10, &mut out).unwrap();
        }
        assert_eq!(
            r.missing(Instant::now()),
            Some((1, 0b1001, replay::Shards::MAX))
        );
    }

    #[test]
    fn a_shard_that_answers_a_request_times_the_round_trip() {
        let mut r = Receiver::default();
        let t = Instant::now();
        r.asked(7, t);
        // A re-ask keeps the first ask's clock; another record's shard is
        // no answer.
        r.asked(7, t + Duration::from_millis(10));
        assert_eq!(r.answered(8), None);
        assert_eq!(r.answered(7), Some(t));
        assert_eq!(r.answered(7), None);
        // Once answered, a new hole in the same record starts a new clock.
        r.asked(7, t + Duration::from_millis(40));
        assert_eq!(r.answered(7), Some(t + Duration::from_millis(40)));
    }

    #[test]
    fn a_partly_repaired_hole_is_progress_only_after_its_request() {
        let mut r = Receiver::default();
        let t = Instant::now();
        // Nothing was asked yet: no progress to speak of.
        r.progress = Some((5, t));
        assert_eq!(r.progressed_since_ask(5), None);
        r.last_ask = Some((5, t + Duration::from_millis(10)));
        assert_eq!(r.progressed_since_ask(5), None);
        // A shard of the hole arrives after the request: progress.
        r.progress = Some((5, t + Duration::from_millis(260)));
        assert_eq!(
            r.progressed_since_ask(5),
            Some(t + Duration::from_millis(260))
        );
        // Progress of another hole is not this hole's.
        assert_eq!(r.progressed_since_ask(6), None);
    }

    #[test]
    fn a_wider_window_holds_more_records_behind_a_hole() {
        // A hole at record 1, one shard in, then single-shard records. When
        // the hole goes, everything held behind it goes with it.
        let stuck = |window: Option<u32>, ids: std::ops::Range<u32>| {
            let mut r = Receiver {
                motion: true,
                window,
                ..Receiver::default()
            };
            let mut out = Vec::new();
            r.ingest(&packet(0, 1, 0), 200, &mut out).unwrap();
            r.ingest(&packet(1, CHUNK + 1, 0), 200, &mut out).unwrap();
            for id in ids {
                r.ingest(&packet(id, 1, 0), 200, &mut out).unwrap();
                r.missing(Instant::now());
            }
            r.completed
        };
        // The shipped window of 21 holds through record 21.
        assert_eq!(stuck(None, 2..22), 1);
        assert_eq!(stuck(None, 2..23), 22);
        // One widened for a long round trip holds through record 36.
        assert_eq!(stuck(Some(36), 2..37), 1);
        assert_eq!(stuck(Some(36), 2..38), 37);
    }

    #[test]
    fn conceal_gives_up_on_a_hole_after_the_short_wait_not_the_replay_window() {
        // The replay arm, with a hole at record 1 and six records held behind
        // it: well within the replay window of 21.
        let stuck = || {
            let mut r = Receiver::default();
            r.motion = true;
            let mut out = Vec::new();
            r.ingest(&packet(0, 1, 0), 60, &mut out).unwrap();
            r.ingest(&packet(1, CHUNK + 1, 0), 60, &mut out).unwrap();
            for id in 2..8 {
                r.ingest(&packet(id, 1, 0), 60, &mut out).unwrap();
                r.missing(Instant::now());
            }
            assert_eq!(r.completed, 1);
            r
        };
        let aged =
            |r: &mut Receiver| r.gap = r.gap.map(|(n, _)| (n, Instant::now() - CONCEAL_WAIT));
        // Under conceal the hole is skipped once the short wait is over, and
        // the records held behind it go on together.
        let mut conceal = stuck();
        conceal.hold = Some(CONCEAL_WAIT);
        aged(&mut conceal);
        let mut out = Vec::new();
        conceal.ingest(&packet(8, 1, 0), 60, &mut out).unwrap();
        assert_eq!(conceal.completed, 8);
        assert_eq!(conceal.next, 9);
        assert_eq!(out.len(), 7 * 9);
        // Without the switch the same aged hole is still within the replay budget.
        let mut strict = stuck();
        aged(&mut strict);
        strict
            .ingest(&packet(8, 1, 0), 60, &mut Vec::new())
            .unwrap();
        assert_eq!(strict.completed, 1);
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
