//! Small encrypted pictures travel immediately in one datagram. One XOR
//! packet protects up to a reorder window of adjacent pictures, including
//! their different lengths. Larger frames keep the regular spatial FEC.
use super::{fec, CHUNK, HEADER, WINDOW};
use std::collections::BTreeMap;

pub(super) const DATA: u32 = 1 << 29;
const PARITY: u32 = DATA | fec::FLAG as u32;
pub(super) const MAX: usize = CHUNK - 2;

fn packet(id: u32, kind: u32, body: &[u8]) -> Vec<u8> {
    let mut wire = Vec::with_capacity(HEADER + body.len());
    wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
    wire.extend_from_slice(&id.to_be_bytes());
    wire.extend_from_slice(&kind.to_be_bytes());
    wire.extend_from_slice(body);
    wire
}

fn combine(parity: &mut [u8], body: &[u8]) {
    let n = (body.len() as u16).to_be_bytes();
    for (a, b) in parity.iter_mut().zip(n.iter().chain(body)) {
        *a ^= *b;
    }
}

#[derive(Default)]
pub(super) struct Group {
    n: u32,
    last: u32,
    parity: Vec<u8>,
}

impl Group {
    pub fn push(&mut self, id: u32, body: &[u8]) -> Vec<u8> {
        debug_assert!(body.len() <= MAX && (self.n == 0 || self.last + 1 == id));
        self.parity.resize(self.parity.len().max(body.len() + 2), 0);
        combine(&mut self.parity, body);
        self.last = id;
        self.n += 1;
        packet(id, DATA, body)
    }
    pub fn flush(&mut self, force: bool) -> Option<Vec<u8>> {
        if self.n == 0 || (!force && self.n < WINDOW) {
            return None;
        }
        let out = packet(self.last, PARITY | self.n, &self.parity);
        self.parity.clear();
        self.n = 0;
        Some(out)
    }
}

#[derive(Default)]
pub(super) struct History {
    pub(super) motion: bool,
    data: BTreeMap<u32, Vec<u8>>,
    checks: BTreeMap<u32, (u32, Vec<u8>)>,
}

impl History {
    // Called only for authenticated temporal datagrams. Retain a small
    // history even after presentation so a later missing sibling is fixable.
    pub fn observe(&mut self, id: u32, kind: u32, body: &[u8]) -> Option<Vec<u8>> {
        if kind == DATA {
            if body.is_empty() || body.len() > MAX {
                return None;
            }
            self.data.insert(id, body.to_vec());
        } else {
            let n = kind ^ PARITY;
            if !(1..=WINDOW).contains(&n) || n > id + 1 || !(3..=CHUNK).contains(&body.len()) {
                return None;
            }
            self.checks.insert(id, (n, body.to_vec()));
        }
        // A repair may arrive after a full RTT of newer data. Retain the
        // siblings of a replayed XOR group through the whole reorder window,
        // which widens with the round trip.
        let keep = if self.motion {
            super::replay::WINDOW_MAX + WINDOW
        } else {
            2 * WINDOW
        };
        while self.data.len() > keep as usize {
            self.data.pop_first();
        }
        while self.checks.len() > WINDOW as usize {
            self.checks.pop_first();
        }
        let (&last, (n, check)) = self.checks.range(id..).next()?;
        let first = last + 1 - n;
        if id < first {
            return None;
        }
        let mut absent = (first..=last).filter(|i| !self.data.contains_key(i));
        let missing = absent.next()?;
        if absent.next().is_some() {
            return None;
        }
        let mut recovered = check.clone();
        for (_, data) in self.data.range(first..=last) {
            if data.len() + 2 > recovered.len() {
                return None;
            }
            combine(&mut recovered, data);
        }
        self.checks.remove(&last);
        let len = u16::from_be_bytes([recovered[0], recovered[1]]) as usize;
        if len == 0 || len + 2 > recovered.len() {
            return None;
        }
        Some(packet(missing, 0, &recovered[2..2 + len]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reordered_parity_recovers_one_whole_picture_only() {
        let mut group = Group::default();
        for i in 0..4 {
            group.push(i, &vec![i as u8; 50 + i as usize]);
        }
        let parity = group.flush(false).unwrap();
        let mut history = History::default();
        assert!(history.observe(3, PARITY | 4, &parity[HEADER..]).is_none());
        assert!(history.observe(0, DATA, &[0; 50]).is_none());
        assert!(history.observe(2, DATA, &[2; 52]).is_none());
        assert_eq!(
            history.observe(3, DATA, &[3; 53]),
            Some(packet(1, 0, &[1; 51]))
        );
        assert!(group.flush(true).is_none());
    }
    #[test]
    fn partial_group_and_invalid_span() {
        let mut group = Group::default();
        group.push(2, &[17; MAX]);
        assert!(group.flush(false).is_none());
        let mut history = History::default();
        let parity = group.flush(true).unwrap();
        assert!(history.observe(2, PARITY | 4, &parity[HEADER..]).is_none());
        assert!(history.observe(2, PARITY | 1, &[1, 2, 3]).is_none());
        assert_eq!(
            history.observe(2, PARITY | 1, &parity[HEADER..]),
            Some(packet(2, 0, &[17; MAX]))
        );
    }
}
