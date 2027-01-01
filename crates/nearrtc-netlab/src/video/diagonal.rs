//! Pair records four slots apart. Send their check four slots after the
//! second member. A run of four lost slots erases at most one member.
use super::{fec, Frame, CHUNK, HEADER};
use std::collections::{BTreeMap, VecDeque};
pub(super) const MAX: usize = 3072;
pub(super) const FLAG: usize = 1 << 28;

#[derive(Default)]
pub(super) struct Sender {
    recent: VecDeque<(u32, Vec<u8>)>,
    phase: usize,
}
fn check(first: u32, a: &[u8], b: &[u8]) -> Vec<Vec<u8>> {
    let mut buf = vec![0; a.len().max(b.len()) + 4];
    buf[..2].copy_from_slice(&(a.len() as u16).to_be_bytes());
    buf[2..4].copy_from_slice(&(b.len() as u16).to_be_bytes());
    for bytes in [a, b] {
        for (o, x) in buf[4..].iter_mut().zip(bytes) {
            *o ^= x;
        }
    }
    buf.chunks(CHUNK)
        .enumerate()
        .map(|(i, data)| {
            let mut packet = Vec::with_capacity(HEADER + data.len());
            packet.extend_from_slice(&(buf.len() as u32).to_be_bytes());
            packet.extend_from_slice(&first.to_be_bytes());
            packet.extend_from_slice(&((FLAG | fec::FLAG | i) as u32).to_be_bytes());
            packet.extend_from_slice(data);
            packet
        })
        .collect()
}
impl Sender {
    fn drain_one(&mut self) -> Vec<Vec<u8>> {
        let Some((id, body)) = self.recent.pop_front() else {
            return vec![];
        };
        let pair = self.phase < 4;
        self.phase = (self.phase + 1) % 8;
        if !pair {
            return vec![];
        }
        let other = self
            .recent
            .get(3)
            .map(|(_, d)| d.as_slice())
            .unwrap_or_default();
        check(id, &body, other)
    }
    pub fn push(&mut self, id: u32, data: &[u8]) -> Vec<Vec<u8>> {
        // The check normally leaves once eight records are held, four slots
        // after its second member. Experiment `check_delay` lowers that.
        let out = if self.recent.len() == super::lab().check_delay {
            self.drain_one()
        } else {
            vec![]
        };
        self.recent.push_back((id, data.to_vec()));
        out
    }
    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        let mut packets = vec![];
        while !self.recent.is_empty() {
            packets.extend(self.drain_one());
        }
        self.phase = 0;
        packets
    }
}
#[derive(Default)]
pub(super) struct Decoder {
    history: BTreeMap<u32, Vec<u8>>,
    checks: BTreeMap<u32, (Vec<u8>, u8)>,
}
impl Decoder {
    pub fn keep(&mut self, id: u32, data: &[u8]) {
        if data.len() <= MAX {
            self.history.insert(id, data.to_vec());
        }
        while self.history.len() > 12 {
            self.history.pop_first();
        }
    }
    pub fn observe(
        &mut self,
        id: u32,
        field: usize,
        size: usize,
        body: &[u8],
        next: u32,
        frames: &BTreeMap<u32, Frame>,
    ) -> Option<(u32, Vec<u8>)> {
        let part = field ^ (FLAG | fec::FLAG);
        if !(5..=MAX + 4).contains(&size)
            || part >= size.div_ceil(CHUNK)
            || id + 4 < next
            || id > next + super::replay::WINDOW
        {
            return None;
        }
        let off = part * CHUNK;
        if body.len() != (size - off).min(CHUNK) {
            return None;
        }
        let (buf, bits) = self.checks.entry(id).or_insert_with(|| (vec![0; size], 0));
        if buf.len() != size {
            return None;
        }
        buf[off..off + body.len()].copy_from_slice(body);
        *bits |= 1 << part;
        let done = *bits == (1 << size.div_ceil(CHUNK)) - 1;
        self.checks.retain(|&n, _| n + 4 >= next);
        if !done {
            return None;
        }
        let (buf, _) = self.checks.remove(&id)?;
        let a = u16::from_be_bytes([buf[0], buf[1]]) as usize;
        let b = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if a == 0 || a.max(b) + 4 != size {
            return None;
        }
        let get = |n| {
            self.history
                .get(&n)
                .or_else(|| frames.get(&n).filter(|f| f.remaining == 0).map(|f| &f.data))
        };
        let (lost, len, other) = match (get(id), get(id + 4)) {
            (None, _) if b == 0 => (id, a, &[][..]),
            (None, Some(other)) if other.len() == b => (id, a, &other[..]),
            (Some(other), None) if b != 0 && other.len() == a => (id + 4, b, &other[..]),
            _ => return None,
        };
        if lost < next {
            return None;
        }
        let mut data = buf[4..4 + len].to_vec();
        for (x, y) in data.iter_mut().zip(other) {
            *x ^= y;
        }
        Some((lost, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{replay, send::delayed_packets, Receiver};
    use std::time::Instant;

    fn motion() -> Receiver {
        Receiver {
            next: 1,
            completed: 1,
            delayed: true,
            motion: true,
            ..Receiver::default()
        }
    }

    #[test]
    fn four_slot_blackout_at_any_alignment_keeps_every_reference() {
        for start in 1..=16 {
            let mut sender = Sender::default();
            let mut rx = motion();
            let mut out = vec![];
            let mut expected = vec![];
            for id in 1u32..=36 {
                let size = [MAX, 61, 1250, 870, 1101, 121, 700, 2399][id as usize % 8];
                let data = vec![id as u8; size];
                expected.extend_from_slice(&id.to_be_bytes());
                expected.extend_from_slice(&(size as u32).to_be_bytes());
                expected.extend_from_slice(&data);
                let checks = sender.push(id, &data);
                if (start..start + 4).contains(&id) {
                    continue;
                }
                for p in checks
                    .iter()
                    .rev()
                    .chain(delayed_packets(id, &data).iter().rev())
                {
                    assert!(p.len() <= HEADER + CHUNK);
                    rx.ingest(p, 100, &mut out).unwrap();
                }
            }
            assert_eq!(rx.next, 37, "gap starts at {start}");
            assert_eq!(rx.repaired, 4);
            assert!(out == expected);
        }
    }

    #[test]
    fn both_siblings_missing_still_needs_a_targeted_request() {
        let mut rx = motion();
        let mut out = vec![];
        for p in check(1, &[1; 500], &[5; 720]) {
            rx.ingest(&p, 100, &mut out).unwrap();
        }
        for id in 2..=6 {
            if id == 5 {
                continue;
            }
            for p in delayed_packets(id, &[0; 80]) {
                rx.ingest(&p, 100, &mut out).unwrap();
            }
        }
        assert!(out.is_empty());
        assert_eq!(
            rx.missing(Instant::now()),
            Some((1, 17, super::replay::Shards::MAX))
        );
    }

    #[test]
    fn compact_retransmission_matches_the_original_fragment_layout() {
        let mut h = replay::History::default();
        let mut rx = motion();
        let mut out = vec![];
        let raw = vec![123; MAX];
        let t = Instant::now();
        h.store(1, &raw, false, true, t);
        let pieces = delayed_packets(1, &raw);
        assert_eq!(pieces.len(), 3);
        for p in [&pieces[0], &pieces[2]] {
            rx.ingest(p, 100, &mut out).unwrap();
        }
        let repair = h.take(1, 1, 2, t);
        assert_eq!(repair, vec![pieces[1].clone()]);
        rx.ingest(&repair[0], 100, &mut out).unwrap();
        assert_eq!(&out[8..], &raw);
    }

    #[test]
    fn pause_drains_unpaired_data_and_restarts_the_schedule() {
        let mut sender = Sender::default();
        sender.push(1, &[11; 90]);
        let mut out = vec![];
        let mut rx = motion();
        for p in sender.finish() {
            rx.ingest(&p, 100, &mut out).unwrap();
        }
        assert_eq!(&out[8..], &[11; 90]);
        assert!(sender.finish().is_empty());
        for i in 20..28 {
            assert!(sender.push(i, &[1; 100]).is_empty());
        }
        let packets = sender.push(28, &[2; 200]);
        assert_eq!(&packets[0][4..8], &20u32.to_be_bytes());
    }
}
