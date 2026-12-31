//! Short motion repair. Keep the encrypted record and regenerate its original
//! data shards on demand. Every retransmission gets a fresh path sequence.
use super::{balanced_stride, fec, temporal, BALANCED, HEADER};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub(super) const WINDOW: u32 = 21;
pub(super) const WAIT: Duration = Duration::from_millis(550);
const LIMIT: usize = 7 * 1024;
const HISTORY: usize = 32;
const MAX_AGE: Duration = Duration::from_millis(950);
pub(super) const MASK: u8 = 0x1f;
pub(super) const HINT: u8 = 0x80;

struct Record {
    id: u32,
    at: Instant,
    body: Vec<u8>,
    compact: bool,
}

#[derive(Default)]
pub(super) struct History {
    frames: VecDeque<Record>,
    last: Option<Instant>,
}

impl History {
    pub fn store(&mut self, id: u32, body: &[u8], independent: bool, compact: bool, now: Instant) {
        // Do not replay across a pause or an independently decodable reset.
        if independent || body.is_empty() || body.len() > LIMIT {
            self.frames.clear();
            return;
        }
        if self.frames.len() == HISTORY {
            self.frames.pop_front();
        }
        self.frames.push_back(Record {
            id,
            at: now,
            body: body.to_vec(),
            compact,
        });
    }

    pub fn take(&mut self, first: u32, flags: u8, fragments: u16, now: Instant) -> Vec<Vec<u8>> {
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
            && fragments == u16::MAX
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
            let small = rec.body.len() <= temporal::MAX;
            let stride = if small {
                rec.body.len()
            } else if rec.compact {
                super::CHUNK
            } else {
                balanced_stride(rec.body.len())
            };
            // Only the leading, partially received picture has a shard map.
            let wanted = |i: usize| offset != 0 || (fragments & (1 << i)) != 0;
            let cost = rec
                .body
                .chunks(stride)
                .enumerate()
                .filter(|(i, _)| wanted(*i))
                .map(|(_, data)| data.len() + HEADER + 41 + 28)
                .sum::<usize>();
            if bytes + cost > LIMIT {
                break;
            }
            bytes += cost;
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
            for (i, data) in rec.body.chunks(stride).enumerate() {
                if !wanted(i) {
                    continue;
                }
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
            if bytes + cost <= LIMIT {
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
        [self.last, self.previous]
            .into_iter()
            .flatten()
            .any(|(start, mask, t)| {
                id >= start
                    && id - start < 5
                    && mask & (1 << (id - start)) != 0
                    && now.duration_since(t) < WAIT
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Receiver;

    fn frame_id(w: &[u8]) -> u32 {
        u32::from_be_bytes(w[4..8].try_into().unwrap())
    }
    #[test]
    fn replay_selects_missing_frames_and_bounds_outstanding_traffic() {
        let now = Instant::now();
        let mut history = History::default();
        for i in 1..=40 {
            history.store(i, &[7; 500], false, false, now);
        }
        assert_eq!(history.frames.len(), HISTORY);
        assert!(history.take(1, 1, u16::MAX, now).is_empty());
        assert!(history.take(20, 0, u16::MAX, now).is_empty());
        assert!(history.take(20, 0x41, u16::MAX, now).is_empty());
        let replay = history.take(20, 0b10101, u16::MAX, now);
        assert_eq!(
            replay.iter().map(|p| frame_id(p)).collect::<Vec<_>>(),
            vec![20, 22, 24]
        );
        assert!(history.take(25, 1, u16::MAX, now).is_empty());
        assert!(history
            .take(25, 1, u16::MAX, now + MAX_AGE + Duration::from_millis(1))
            .is_empty());
        history.store(41, &[0; 100], true, false, now);
        assert!(history.frames.is_empty());
        for i in 42..47 {
            history.store(i, &[8; 2500], false, false, now);
        }
        let packets = history.take(42, HINT | MASK, u16::MAX, now + Duration::from_millis(160));
        assert_eq!(frame_id(packets.last().unwrap()), 43);
        assert!(packets.iter().map(|p| p.len() + 69).sum::<usize>() <= LIMIT);
        history.store(47, &[2; LIMIT + 1], false, false, now);
        assert!(history.frames.is_empty());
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
        let all = history.take(8, 3, u16::MAX, now);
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
            assert_eq!(r.missing(t), Some((3, 0xf, u16::MAX)));
        }
        assert!(out.is_empty());
        let mut history = History::default();
        for i in 3..7 {
            history.store(i, &[i as u8; 10], false, false, t);
        }
        for p in history.take(3, HINT | 15, u16::MAX, t + Duration::from_millis(240)) {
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
        let packets = h.take(1, HINT | 15, u16::MAX, now);
        assert!(packets.iter().map(|v| v.len() + 69).sum::<usize>() <= LIMIT);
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
        let p = h.take(10, HINT | 15, u16::MAX, now);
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
}
