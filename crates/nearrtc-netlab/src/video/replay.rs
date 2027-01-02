//! Short motion repair. Keep the encrypted record and regenerate its original
//! data shards on demand. Every retransmission gets a fresh path sequence.
use super::{balanced_stride, fec, temporal, BALANCED, HEADER};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Records a hole may hold back while it waits: 21 is about 350 ms at 60 fps.
/// `window` widens it for a longer wait.
pub(super) const WINDOW: u32 = 21;
/// The shipped replay budget for a missing record. `Path::waits` raises it on
/// a long round trip.
pub(super) const WAIT: Duration = Duration::from_millis(550);

/// The reorder window that covers a hole's whole wait at 60 fps: the shipped
/// 21 records for the shipped budget, more for a longer one.
pub(super) fn window(hold: Duration) -> u32 {
    if hold <= WAIT {
        return WINDOW;
    }
    WINDOW + (hold - WAIT).as_millis() as u32 * 60 / 1000
}
/// The longest wait a hole gets, and the window that covers it.
pub(super) const LONGEST: Duration = Duration::from_millis(1000);
pub(super) const WINDOW_MAX: u32 = 48;
/// What one request may put back on the wire: a whole keyframe, once.
const BUDGET: usize = 192 * 1024;
/// The largest record kept for replay: a 4K keyframe at 60 Mbps is 1–1.5 MB.
const KEEP: usize = 2 * 1024 * 1024;
/// Four seconds at 60 fps, and in bytes two seconds of a 25 Mbps picture:
/// the history follows the bitrate, not a count of pictures.
const HISTORY: usize = 256;
const BYTES: usize = 8 * 1024 * 1024;
/// Two seconds: the longest hole wait and a round trip behind it.
const MAX_AGE: Duration = Duration::from_millis(2000);
/// A picture younger than this is probably still on its way. The viewer's
/// predictor asks for four records after any 45 ms silence — the encoder
/// takes that long over a keyframe — and those are records the sender has
/// only just sent; re-sending them whole was a 60-datagram burst a keyframe.
const IN_FLIGHT: Duration = Duration::from_millis(35);
/// After a repair's shards have partly arrived, the hole is asked again
/// this long after the last of them: what is still missing is known, and
/// the rest of that repair is not coming.
pub(super) const PROGRESS_GAP: Duration = Duration::from_millis(40);
pub(super) const MASK: u8 = 0x1f;
pub(super) const HINT: u8 = 0x80;
/// The first hole's missing shards, one bit each; a shard past the map is
/// asked for by implication. All ones names no hole in particular.
pub(super) type Shards = u128;

struct Record {
    id: u32,
    at: Instant,
    body: Vec<u8>,
    compact: bool,
}

#[derive(Default)]
pub(super) struct History {
    frames: VecDeque<Record>,
    bytes: usize,
    last: Option<Instant>,
}

impl History {
    pub fn store(&mut self, id: u32, body: &[u8], _independent: bool, compact: bool, now: Instant) {
        // A keyframe is kept like any other picture (its own lost shards are
        // the most expensive hole there is) and retires nothing: the picture
        // just before it is asked for while the keyframe waits behind the hole.
        // MAX_AGE, HISTORY and BYTES bound the memory.
        if body.is_empty() || body.len() > KEEP {
            return;
        }
        self.bytes += body.len();
        self.frames.push_back(Record {
            id,
            at: now,
            body: body.to_vec(),
            compact,
        });
        while self.frames.len() > HISTORY
            || self.bytes > BYTES
            || self
                .frames
                .front()
                .is_some_and(|rec| now.duration_since(rec.at) > MAX_AGE)
        {
            let Some(old) = self.frames.pop_front() else {
                break;
            };
            self.bytes -= old.body.len();
        }
    }

    pub fn take(&mut self, first: u32, flags: u8, fragments: Shards, now: Instant) -> Vec<Vec<u8>> {
        let mask = flags & MASK;
        if mask & 1 == 0
            || flags & !(MASK | HINT) != 0
            || self
                .last
                .is_some_and(|prev| now.duration_since(prev) < Duration::from_millis(135))
        {
            return vec![];
        }
        let Some(start) = self.frames.iter().position(|r| r.id == first) else {
            return vec![];
        };
        // Send the available suffix even when fewer than four deltas were
        // produced before a capture pause. An explicit hold clears history.
        let mut packets = vec![];
        let mut checks = vec![];
        let mut group = temporal::Group::default();
        // Predictions request a contiguous prefix of at most four full
        // records. Gap-specific requests keep their exact shard selection.
        let protect = flags & HINT != 0
            && fragments == Shards::MAX
            && (mask + 1).is_power_of_two()
            && (3..=15).contains(&mask);
        let mut bytes = 0;
        for (offset, rec) in self.frames.range(start..).take(5).enumerate() {
            if rec.id != first + offset as u32 || now.duration_since(rec.at) > MAX_AGE {
                break;
            }
            if mask & (1 << offset) == 0 {
                continue;
            }
            if now.duration_since(rec.at) < IN_FLIGHT {
                break;
            }
            let small = rec.body.len() <= temporal::MAX;
            let stride = if small {
                rec.body.len()
            } else if rec.compact {
                super::CHUNK
            } else {
                balanced_stride(rec.body.len())
            };
            // Only the leading, partially received picture has a shard map;
            // past its 128 bits everything is wanted.
            let wanted = |i: usize| offset != 0 || i >= 128 || (fragments & (1 << i)) != 0;
            let cost = |list: &[(usize, &[u8])]| {
                list.iter()
                    .map(|(_, data)| data.len() + HEADER + 41 + 28)
                    .sum::<usize>()
            };
            let mut shards: Vec<(usize, &[u8])> = rec
                .body
                .chunks(stride)
                .enumerate()
                .filter(|(i, _)| wanted(*i))
                .collect();
            if bytes + cost(&shards) > BUDGET {
                // A picture behind the hole is all or nothing. The hole's own
                // shards go out as far as the budget reaches: the next request
                // names what is still missing.
                if offset != 0 {
                    break;
                }
                let mut n = 0;
                while n < shards.len() && bytes + cost(&shards[..=n]) <= BUDGET {
                    n += 1;
                }
                if n == 0 {
                    break;
                }
                shards.truncate(n);
            }
            bytes += cost(&shards);
            if protect {
                if small {
                    group.push(rec.id, &rec.body);
                } else {
                    checks.extend(group.flush(true));
                    // All replayable pictures fit one spatial parity group.
                    let mut msg = Vec::with_capacity(HEADER + stride);
                    msg.extend_from_slice(&(rec.body.len() as u32).to_be_bytes());
                    msg.extend_from_slice(&rec.id.to_be_bytes());
                    msg.extend_from_slice(
                        &(((if rec.compact { 0 } else { BALANCED }) | fec::FLAG) as u32)
                            .to_be_bytes(),
                    );
                    msg.extend_from_slice(&fec::encode(&rec.body, stride)[0]);
                    checks.push(msg);
                }
            }
            for &(i, data) in &shards {
                let kind = if small {
                    temporal::DATA
                } else if rec.compact {
                    i as u32
                } else {
                    (BALANCED | i) as u32
                };
                let mut msg = Vec::with_capacity(HEADER + data.len());
                msg.extend_from_slice(&(rec.body.len() as u32).to_be_bytes());
                msg.extend_from_slice(&rec.id.to_be_bytes());
                msg.extend_from_slice(&kind.to_be_bytes());
                msg.extend_from_slice(data);
                packets.push(msg);
            }
        }
        // Transmit the requested data first. Never drop a requested
        // record to make room for parity, or exceed the original budget.
        checks.extend(group.flush(true));
        for check in checks {
            let cost = check.len() + 41 + 28;
            if bytes + cost <= BUDGET {
                bytes += cost;
                packets.push(check);
            }
        }
        if !packets.is_empty() {
            self.last = Some(now);
        }
        packets
    }
}

#[derive(Default)]
pub(super) struct Requests {
    last: Option<(u32, u8, Instant)>,
    previous: Option<(u32, u8, Instant)>,
    hint: Option<Instant>,
    /// How long a request for a hole keeps the next one for it back: a round
    /// trip and the sender's reaction, set by `Path`. Zero is the shipped
    /// budget, `WAIT`.
    pub(super) retry: Duration,
}
impl Requests {
    pub fn predict(&mut self, id: u32, silence: Duration, now: Instant) -> Option<(u32, u8)> {
        const FOUR: u8 = 0b1111;
        if self.start(id, HINT | FOUR, now) {
            return Some((id, HINT | FOUR));
        }
        // A jitter spike can precede the actual outage. If the decoder has
        // advanced into the predicted range, the new gap may extend past
        // it. Cover only the exposed suffix, once per original prediction.
        let (base, mask, at) = self.last?;
        if self.hint != Some(at)
            || mask != FOUR
            || id <= base
            || silence < Duration::from_millis(70)
            || now.duration_since(at) > Duration::from_millis(350)
        {
            return None;
        }
        let first = id.max(base + 4);
        let extra = (1u8 << (id - base).min(4)) - 1;
        self.start(first, extra, now)
            .then_some((first, HINT | extra))
    }

    pub fn start(&mut self, id: u32, flags: u8, now: Instant) -> bool {
        if id == 0
            || self.pending(id, now)
            || self
                .last
                .is_some_and(|(_, _, t)| now.duration_since(t) < Duration::from_millis(155))
        {
            return false;
        }
        if flags & HINT != 0 {
            if self
                .hint
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(450))
            {
                return false;
            }
            self.hint = Some(now);
        }
        self.previous = self.last.replace((id, flags & MASK, now));
        true
    }

    /// Like `start` without the spacing rule, for a different hole that is
    /// already proven while an earlier request is still in flight.
    pub fn start_unspaced(&mut self, id: u32, flags: u8, now: Instant) -> bool {
        if id == 0 || self.pending(id, now) {
            return false;
        }
        self.previous = self.last.replace((id, flags & MASK, now));
        true
    }

    pub fn pending(&self, id: u32, now: Instant) -> bool {
        let retry = if self.retry.is_zero() {
            WAIT
        } else {
            self.retry
        };
        [self.last, self.previous]
            .into_iter()
            .flatten()
            .any(|(start, mask, t)| {
                id >= start
                    && id - start < 5
                    && mask & (1 << (id - start)) != 0
                    && now.duration_since(t) < retry
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Receiver;
    use crate::video::{BALANCED, CHUNK, HEADER};

    fn frame_id(w: &[u8]) -> u32 {
        u32::from_be_bytes(w[4..8].try_into().unwrap())
    }
    #[test]
    fn replay_selects_missing_frames_and_bounds_outstanding_traffic() {
        let now = Instant::now();
        let mut history = History::default();
        for i in 1..=HISTORY as u32 + 40 {
            history.store(i, &[7; 500], false, false, now);
        }
        assert_eq!(history.frames.len(), HISTORY);
        assert_eq!(history.bytes, HISTORY * 500);
        let old = now + IN_FLIGHT + Duration::from_millis(1);
        assert!(history.take(1, 1, Shards::MAX, old).is_empty());
        assert!(history.take(60, 0, Shards::MAX, old).is_empty());
        assert!(history.take(60, 0x41, Shards::MAX, old).is_empty());
        // Too young to be lost: nothing goes back for a record just sent.
        assert!(history.take(60, 0b10101, Shards::MAX, now).is_empty());
        let replay = history.take(60, 0b10101, Shards::MAX, old);
        assert_eq!(
            replay.iter().map(|p| frame_id(p)).collect::<Vec<_>>(),
            vec![60, 62, 64]
        );
        // Retired by count, and by age.
        assert!(history
            .take(40, 1, Shards::MAX, now + Duration::from_millis(200))
            .is_empty());
        assert!(history
            .take(60, 1, Shards::MAX, now + MAX_AGE + Duration::from_millis(1))
            .is_empty());
        // A keyframe is kept, and does not retire the picture before it.
        let last = HISTORY as u32 + 40;
        history.store(last + 1, &[0; 100], true, false, now);
        assert_eq!(history.frames.len(), HISTORY);
        let kept = history.take(last + 1, 1, Shards::MAX, now + Duration::from_millis(200));
        assert_eq!(frame_id(&kept[0]), last + 1);
        let before = history.take(last, 1, Shards::MAX, now + Duration::from_millis(400));
        assert_eq!(frame_id(&before[0]), last);
        for i in last + 2..last + 7 {
            history.store(i, &[8; 2500], false, false, now);
        }
        let packets = history.take(
            last + 2,
            HINT | MASK,
            Shards::MAX,
            now + Duration::from_millis(600),
        );
        assert_eq!(frame_id(packets.last().unwrap()), last + 6);
        assert!(packets.iter().map(|p| p.len() + 69).sum::<usize>() <= BUDGET);
        history.store(last + 7, &[2; KEEP + 1], false, false, now);
        assert_eq!(history.frames.len(), HISTORY);
    }

    #[test]
    fn the_history_follows_the_bitrate_and_a_big_picture_goes_out_in_budget_sized_parts() {
        let now = Instant::now();
        let mut h = History::default();
        // A 4K keyframe: kept whole, and one request carries the budget's
        // worth of its shards — the next request names what is still missing.
        let key = vec![5u8; 1024 * 1024];
        h.store(1, &key, true, false, now);
        assert_eq!(h.bytes, key.len());
        let first = h.take(1, 1, Shards::MAX, now + Duration::from_millis(40));
        let sent: usize = first.iter().map(|p| p.len() + 69).sum();
        assert!(!first.is_empty());
        assert!(sent <= BUDGET && BUDGET - sent < CHUNK + 69);
        // Bytes bound it: 8 MB of 1 MB pictures leaves eight.
        for i in 2..=12 {
            h.store(i, &key, false, false, now + Duration::from_millis(i as u64));
        }
        assert_eq!(h.frames.len(), BYTES / key.len());
        assert_eq!(h.frames.front().unwrap().id, 5);
        // Time bounds it too: two seconds retire everything before them.
        h.store(
            13,
            &[1; 10],
            false,
            false,
            now + MAX_AGE + Duration::from_secs(2),
        );
        assert_eq!(h.frames.len(), 1);
        assert_eq!(h.bytes, 10);
    }

    #[test]
    fn a_keyframes_lost_shards_are_replayed_and_a_full_size_delta_is_kept() {
        let now = Instant::now();
        let mut h = History::default();
        // A 1080p keyframe at 8 Mbps: 100 shards of CHUNK, three lost.
        let key = vec![9u8; super::super::CHUNK * 100];
        h.store(500, &key, true, false, now);
        assert_eq!(h.frames.len(), 1);
        let lost = (1 << 40) | (1 << 41) | (1 << 77);
        let packets = h.take(500, 1, lost, now + Duration::from_millis(40));
        assert_eq!(packets.len(), 3);
        assert_eq!(frame_id(&packets[0]), 500);
        // The wire header's third field is the shard's index (BALANCED is a flag).
        let index =
            |p: &[u8]| u32::from_be_bytes(p[8..12].try_into().unwrap()) & !(BALANCED as u32);
        assert_eq!(
            packets.iter().map(|p| index(p)).collect::<Vec<_>>(),
            vec![40, 41, 77]
        );
        assert_eq!(
            packets.iter().map(|p| p.len()).sum::<usize>(),
            3 * (HEADER + CHUNK)
        );
        // A shard past the map's 128 bits is asked for by implication.
        let wide = vec![9u8; CHUNK * 140];
        h.store(501, &wide, true, false, now);
        let tail = h.take(501, 1, 1 << 5, now + Duration::from_millis(200));
        assert_eq!(tail.len(), 13);
        // What an 8 Mbps 60 fps picture is: 17 KB, kept like any other.
        h.store(502, &[8; 17 * 1024], false, false, now);
        assert_eq!(h.frames.len(), 3);
    }

    #[test]
    fn selective_shard_releases_later_pictures_in_order() {
        let now = Instant::now();
        let mut history = History::default();
        let mut r = Receiver {
            motion: true,
            next: 8,
            completed: 8,
            ..Receiver::default()
        };
        let mut output = vec![];
        let payload = vec![73; 1600];
        history.store(8, &payload, false, false, now);
        history.store(9, &[3; 54], false, false, now);
        let all = history.take(8, 3, Shards::MAX, now + Duration::from_millis(40));
        for (idx, p) in all.iter().enumerate() {
            if idx != 2 {
                r.ingest(p, 100, &mut output).unwrap();
            }
        }
        assert!(output.is_empty());
        let (first, mask, shards) = r.missing(now).unwrap();
        assert_eq!((first, mask, shards), (8, 1, 4));
        let one = history.take(first, mask, shards, now + Duration::from_millis(240));
        assert_eq!(one, vec![all[2].clone()]);
        r.ingest(&one[0], 100, &mut output).unwrap();
        assert_eq!((r.next, r.completed), (10, 10));
        assert_eq!(&output[8..1608], &payload);
        assert_eq!(&output[1616..], &[3; 54]);
    }

    #[test]
    fn bounded_wait_survives_a_burst_then_expires() {
        let t = Instant::now();
        let mut group = temporal::Group::default();
        let mut r = Receiver {
            motion: true,
            next: 3,
            completed: 3,
            ..Receiver::default()
        };
        let mut out = vec![];
        for id in 7..17 {
            r.ingest(&group.push(id, &[id as u8; 10]), 100, &mut out)
                .unwrap();
            group.flush(false);
            assert_eq!(r.missing(t), Some((3, 0xf, Shards::MAX)));
        }
        assert!(out.is_empty());
        let mut history = History::default();
        for i in 3..7 {
            history.store(i, &[i as u8; 10], false, false, t);
        }
        for p in history.take(3, HINT | 15, Shards::MAX, t + Duration::from_millis(240)) {
            r.ingest(&p, 100, &mut out).unwrap();
        }
        assert_eq!((r.next, r.completed), (17, 17));
        assert_eq!(out.len(), 14 * 18);
        r.gap = Some((17, Instant::now() - WAIT));
        let mut g = temporal::Group::default();
        r.ingest(&g.push(22, &[7; 100]), 100, &mut out).unwrap();
        assert_eq!(r.next, 23);
        assert_eq!(r.completed, 18);
    }

    #[test]
    fn losing_one_repair_datagram_does_not_break_the_chain() {
        let now = Instant::now();
        let mut h = History::default();
        let mut expected = vec![];
        for (i, len) in [(1u32, 950), (2, 830), (3, 1170), (4, 940)] {
            let body = vec![i as u8; len];
            h.store(i, &body, false, false, now);
            expected.extend_from_slice(&i.to_be_bytes());
            expected.extend_from_slice(&(len as u32).to_be_bytes());
            expected.extend_from_slice(&body);
        }
        let packets = h.take(1, HINT | 15, Shards::MAX, now + Duration::from_millis(40));
        assert!(packets.iter().map(|v| v.len() + 69).sum::<usize>() <= BUDGET);
        for lost in 0..packets.len() {
            let mut r = Receiver {
                motion: true,
                next: 1,
                completed: 1,
                ..Receiver::default()
            };
            let mut out = vec![];
            // Future frames are already waiting after propagation and RTT.
            for id in 5..=16 {
                let mut g = temporal::Group::default();
                r.ingest(&g.push(id, &[19; 50]), 100, &mut out).unwrap();
            }
            for (i, p) in packets.iter().enumerate() {
                if i != lost {
                    r.ingest(p, 100, &mut out).unwrap();
                }
            }
            assert_eq!(r.next, 17, "lost datagram {lost}");
            assert!(out.starts_with(&expected));
        }
    }

    #[test]
    fn a_second_gap_during_repair_covers_only_the_new_suffix() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut r = Requests::default();
        assert_eq!(r.predict(21, ms(52), t), Some((21, HINT | 15)));
        assert_eq!(r.predict(24, ms(59), t + ms(151)), None);
        assert_eq!(r.predict(24, ms(77), t + ms(173)), Some((25, HINT | 7)));
        for id in 21..=27 {
            assert!(r.pending(id, t + ms(250)));
        }
        assert!(!r.pending(28, t + ms(250)));
        assert_eq!(r.predict(26, ms(81), t + ms(340)), None);
        assert_eq!(r.predict(29, ms(94), t + ms(380)), None);
        assert_eq!(r.predict(34, ms(54), t + ms(520)), Some((34, HINT | 15)));
        assert!(!r.pending(21, t + ms(700)));
    }

    #[test]
    fn short_tail_and_request_coalescing() {
        let now = Instant::now();
        let mut h = History::default();
        h.store(10, &[3; 100], false, false, now);
        let p = h.take(10, HINT | 15, Shards::MAX, now + Duration::from_millis(40));
        assert_eq!(frame_id(&p[0]), 10);
        let mut req = Requests::default();
        assert!(!req.start(0, 1, now));
        assert!(req.start(10, HINT | 15, now));
        assert!(!req.start(11, 1, now + Duration::from_millis(264)));
        assert!(req.pending(13, now + Duration::from_millis(300)));
        assert!(!req.pending(14, now));
        assert!(req.start(14, 1, now + Duration::from_millis(301)));
        assert!(!req.pending(14, now + WAIT + WAIT));
    }

    #[test]
    fn a_hole_stays_pending_for_a_round_trip_when_the_path_says_so() {
        let now = Instant::now();
        let mut req = Requests::default();
        req.retry = Duration::from_millis(310);
        assert!(req.start(10, 1, now));
        assert!(req.pending(10, now + Duration::from_millis(300)));
        assert!(!req.pending(10, now + Duration::from_millis(320)));
        assert!(req.start(10, 1, now + Duration::from_millis(320)));
    }
}
