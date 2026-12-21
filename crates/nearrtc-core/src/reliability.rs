//! Pure-logic reliability for packet streams.
//!
//! The layer models the two halves of a reliable stream as independent
//! instances that never share state:
//!
//! * [`SendSequencer`] stamps outgoing packets with a monotonically
//!   increasing [`Seq`] and a deadline derived from
//!   [`TrafficClass::default_deadline_ms`].
//! * [`RecvBuffer`] receives packets by sequence number, drops duplicates,
//!   holds out-of-order packets in a bounded reorder buffer and releases
//!   them strictly in ascending order — never after their deadline.
//!
//! Every time-dependent method takes an explicit `now_ms` argument: the
//! module has no clock, performs no I/O, contains no unsafe code and holds
//! no global state, so identical input always produces identical output.
//!
//! A packet pushed into a [`RecvBuffer`] ends up in exactly one of three
//! states — delivered, dropped or still buffered — which keeps the
//! accounting invariant `delivered + dropped + buffered == pushed` true
//! after every operation. Packets given up on while abandoning a blocked
//! gap were never pushed, so they are counted separately as lost.

use core::fmt;
use std::collections::BTreeMap;

use crate::TrafficClass;

/// A send sequence number.
pub type Seq = u64;

/// Storage limits and reorder window of a [`RecvBuffer`].
///
/// All three bounds are inclusive capacity limits; a value of `0` is a
/// degenerate but valid bound (nothing may be buffered).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReorderConfig {
    /// Maximum number of packets held in the reorder buffer at once.
    pub max_packets: usize,
    /// Maximum total payload bytes held in the reorder buffer at once.
    pub max_bytes: usize,
    /// Reorder window in sequence numbers: a packet is eligible for
    /// buffering while its distance from [`RecvBuffer::next_expected`] is
    /// at most `window`; anything further is rejected.
    pub window: u64,
}

impl ReorderConfig {
    /// Builds a configuration from explicit bounds.
    pub fn new(max_packets: usize, max_bytes: usize, window: u64) -> ReorderConfig {
        ReorderConfig {
            max_packets,
            max_bytes,
            window,
        }
    }
}

impl Default for ReorderConfig {
    fn default() -> Self {
        ReorderConfig {
            max_packets: 256,
            max_bytes: 64 * 1024,
            window: 1024,
        }
    }
}

/// Why a pushed packet was dropped instead of delivered or buffered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reject {
    /// The sequence number is below the next expected one or is already
    /// buffered: the packet is a duplicate.
    Duplicate {
        /// The duplicated sequence number.
        seq: Seq,
    },
    /// The sequence number lies beyond `next_expected + window`.
    BeyondWindow {
        /// The rejected sequence number.
        seq: Seq,
        /// The window it was rejected against.
        window: u64,
    },
    /// Buffering the packet would have exceeded `max_packets` or
    /// `max_bytes`. Existing buffered packets are never evicted.
    BufferFull {
        /// The rejected sequence number.
        seq: Seq,
    },
    /// The packet's deadline had already passed when it arrived out of
    /// order, so it was never buffered.
    DeadlineExceeded {
        /// The dropped sequence number.
        seq: Seq,
    },
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reject::Duplicate { seq } => write!(f, "duplicate packet at seq {seq}"),
            Reject::BeyondWindow { seq, window } => {
                write!(f, "seq {seq} lies beyond the reorder window {window}")
            }
            Reject::BufferFull { seq } => write!(f, "reorder buffer full, seq {seq} dropped"),
            Reject::DeadlineExceeded { seq } => {
                write!(f, "deadline already passed for seq {seq}")
            }
        }
    }
}

impl std::error::Error for Reject {}

/// A packet handed over for delivery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Released {
    /// The packet's sequence number.
    pub seq: Seq,
    /// The packet's payload.
    pub payload: Vec<u8>,
}

/// Outcome of pushing one packet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Pushed {
    /// The packet was buffered behind a gap; nothing is deliverable yet.
    Buffered,
    /// The packet and every packet it unblocked were delivered, in strictly
    /// ascending sequence order. The pushed packet comes first.
    Delivered(Vec<Released>),
}

/// Cumulative counters of a [`RecvBuffer`].
///
/// `delivered + dropped + buffered == pushed` holds at every instant;
/// `lost` sequence positions were never pushed and therefore sit outside
/// that sum.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stats {
    /// Push calls seen, accepted or rejected.
    pub pushed: u64,
    /// Packets handed over for delivery.
    pub delivered: u64,
    /// Packets dropped for any reason; equals the sum of the four reason
    /// counters below.
    pub dropped: u64,
    /// Sequence positions given up on while abandoning a blocked gap. A
    /// position whose own packet expired at the same instant counts here
    /// too, so a position may appear in both `lost` and `expired`.
    pub lost: u64,
    /// Drops because the packet was a duplicate.
    pub duplicates: u64,
    /// Drops because the packet was beyond the reorder window.
    pub beyond_window: u64,
    /// Drops because the reorder buffer was full.
    pub buffer_full: u64,
    /// Drops because the packet's deadline had passed.
    pub expired: u64,
}

impl Stats {
    /// The drop total recomputed from the four reason counters.
    pub fn dropped_total(&self) -> u64 {
        self.duplicates + self.beyond_window + self.buffer_full + self.expired
    }
}

/// A packet in the reorder buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Buffered {
    payload: Vec<u8>,
    deadline_ms: u64,
}

/// The receive half of the reliability layer: dedup, bounded reordering
/// and deadlines.
///
/// A `RecvBuffer` accepts packets by sequence number and hands them back
/// strictly in ascending order. It never lets more than
/// [`ReorderConfig::max_packets`] packets or [`ReorderConfig::max_bytes`]
/// payload bytes sit in its reorder buffer, no matter how the arrivals are
/// skewed.
///
/// # Deadlines
///
/// A packet that has to wait — because a lower sequence number has not
/// arrived — carries an absolute deadline in ms. Once `now_ms` reaches it,
/// the packet is dropped as [`Reject::DeadlineExceeded`] and can never be
/// delivered late. When the earliest buffered deadline passes and a gap
/// still blocks the head of the stream, the gap is abandoned: its
/// positions are counted lost, [`RecvBuffer::next_expected`] jumps to the
/// lowest surviving packet and the packets behind the gap release.
///
/// A packet that arrives exactly in order is never buffered, so it
/// delivers immediately regardless of its deadline; the deadline bounds
/// queueing delay, not arrival delay. An out-of-order packet whose
/// deadline has already passed is rejected on arrival.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecvBuffer {
    config: ReorderConfig,
    next_expected: Seq,
    buffered: BTreeMap<Seq, Buffered>,
    buffered_bytes: usize,
    high_water_packets: usize,
    high_water_bytes: usize,
    stats: Stats,
}

impl RecvBuffer {
    /// Builds a receive buffer with the given bounds.
    pub fn new(config: ReorderConfig) -> RecvBuffer {
        RecvBuffer {
            config,
            next_expected: 0,
            buffered: BTreeMap::new(),
            buffered_bytes: 0,
            high_water_packets: 0,
            high_water_bytes: 0,
            stats: Stats::default(),
        }
    }

    /// The bounds this buffer was built with.
    pub fn config(&self) -> &ReorderConfig {
        &self.config
    }

    /// The lowest sequence number not yet delivered and not yet given up
    /// on. Buffered packets lie at or above it; one sitting exactly at it
    /// is deliverable now and releases on the next poll or push.
    pub fn next_expected(&self) -> Seq {
        self.next_expected
    }

    /// The lowest buffered sequence number, if anything is buffered.
    pub fn lowest_buffered(&self) -> Option<Seq> {
        self.buffered.keys().next().copied()
    }

    /// Number of packets currently held in the reorder buffer.
    pub fn buffered_packets(&self) -> usize {
        self.buffered.len()
    }

    /// Total payload bytes currently held in the reorder buffer.
    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    /// Peak number of packets ever held in the reorder buffer.
    pub fn high_water_packets(&self) -> usize {
        self.high_water_packets
    }

    /// Peak payload bytes ever held in the reorder buffer.
    pub fn high_water_bytes(&self) -> usize {
        self.high_water_bytes
    }

    /// Cumulative counters.
    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Pushes a packet whose deadline is
    /// `now_ms + class.default_deadline_ms()`.
    pub fn push(
        &mut self,
        seq: Seq,
        payload: Vec<u8>,
        class: TrafficClass,
        now_ms: u64,
    ) -> Result<Pushed, Reject> {
        let deadline_ms = now_ms.saturating_add(u64::from(class.default_deadline_ms()));
        self.push_at(seq, payload, deadline_ms, now_ms)
    }

    /// Pushes a packet with an explicit absolute deadline in ms.
    ///
    /// A duplicate or a packet beyond the window is rejected and counted
    /// without disturbing the buffer. An in-order packet is delivered at
    /// once together with every packet it unblocks. Anything else is
    /// buffered unless the buffer is full or the deadline has passed.
    pub fn push_at(
        &mut self,
        seq: Seq,
        payload: Vec<u8>,
        deadline_ms: u64,
        now_ms: u64,
    ) -> Result<Pushed, Reject> {
        self.stats.pushed += 1;
        self.enforce_deadlines(now_ms);

        if seq < self.next_expected || self.buffered.contains_key(&seq) {
            self.stats.duplicates += 1;
            self.stats.dropped += 1;
            return Err(Reject::Duplicate { seq });
        }
        if seq.saturating_sub(self.next_expected) > self.config.window {
            self.stats.beyond_window += 1;
            self.stats.dropped += 1;
            return Err(Reject::BeyondWindow {
                seq,
                window: self.config.window,
            });
        }
        if seq == self.next_expected {
            return Ok(self.deliver_head(seq, payload));
        }
        if deadline_ms <= now_ms {
            self.stats.expired += 1;
            self.stats.dropped += 1;
            return Err(Reject::DeadlineExceeded { seq });
        }
        if self.buffered.len() + 1 > self.config.max_packets
            || self.buffered_bytes.saturating_add(payload.len()) > self.config.max_bytes
        {
            self.stats.buffer_full += 1;
            self.stats.dropped += 1;
            return Err(Reject::BufferFull { seq });
        }
        let bytes = payload.len();
        self.buffered.insert(
            seq,
            Buffered {
                payload,
                deadline_ms,
            },
        );
        self.buffered_bytes += bytes;
        self.high_water_packets = self.high_water_packets.max(self.buffered.len());
        self.high_water_bytes = self.high_water_bytes.max(self.buffered_bytes);
        Ok(Pushed::Buffered)
    }

    /// Drops every packet whose deadline has passed, abandons a blocking
    /// gap if that is warranted, and returns the lowest buffered packet if
    /// it is deliverable now.
    pub fn poll(&mut self, now_ms: u64) -> Option<Released> {
        self.enforce_deadlines(now_ms);
        self.release_next()
    }

    /// As [`RecvBuffer::poll`], but returns every deliverable packet in
    /// ascending sequence order.
    pub fn drain(&mut self, now_ms: u64) -> Vec<Released> {
        self.enforce_deadlines(now_ms);
        let mut out = Vec::new();
        while let Some(packet) = self.release_next() {
            out.push(packet);
        }
        out
    }

    /// Delivers the in-order packet and every buffered packet it unblocks.
    fn deliver_head(&mut self, seq: Seq, payload: Vec<u8>) -> Pushed {
        let mut delivered = vec![Released { seq, payload }];
        self.stats.delivered += 1;
        self.next_expected = seq.saturating_add(1);
        while let Some(entry) = self.buffered.remove(&self.next_expected) {
            self.buffered_bytes -= entry.payload.len();
            self.stats.delivered += 1;
            delivered.push(Released {
                seq: self.next_expected,
                payload: entry.payload,
            });
            self.next_expected = self.next_expected.saturating_add(1);
        }
        Pushed::Delivered(delivered)
    }

    /// Delivers the lowest buffered packet when it is exactly in order.
    fn release_next(&mut self) -> Option<Released> {
        let entry = self.buffered.remove(&self.next_expected)?;
        self.buffered_bytes -= entry.payload.len();
        self.stats.delivered += 1;
        let seq = self.next_expected;
        self.next_expected = seq.saturating_add(1);
        Some(Released {
            seq,
            payload: entry.payload,
        })
    }

    /// Drops every buffered packet whose deadline has passed and, if that
    /// leaves a gap still blocking the head of the stream, abandons the
    /// gap so the packets behind it can release.
    fn enforce_deadlines(&mut self, now_ms: u64) {
        if self.buffered.is_empty() {
            return;
        }
        let mut expired_packets = 0usize;
        let mut expired_bytes = 0usize;
        let mut expired_max: Option<Seq> = None;
        self.buffered.retain(|&seq, entry| {
            if entry.deadline_ms <= now_ms {
                expired_packets += 1;
                expired_bytes += entry.payload.len();
                expired_max = Some(expired_max.unwrap_or(seq).max(seq));
                false
            } else {
                true
            }
        });
        if expired_packets == 0 {
            return;
        }
        self.buffered_bytes -= expired_bytes;
        let expired = expired_packets as u64;
        self.stats.expired += expired;
        self.stats.dropped += expired;
        self.abandon_gap(expired_max.unwrap_or_default());
    }

    /// Gives up on the sequence positions that block the head of the
    /// stream: everything up to the lowest surviving packet — or, if the
    /// buffer emptied out, up to the last expired packet — is counted lost
    /// and skipped.
    fn abandon_gap(&mut self, expired_max: Seq) {
        let abandon_to = self
            .lowest_buffered()
            .unwrap_or_else(|| expired_max.saturating_add(1));
        if abandon_to > self.next_expected {
            self.stats.lost += abandon_to - self.next_expected;
            self.next_expected = abandon_to;
        }
    }
}

/// The send half of the reliability layer: it stamps each outgoing packet
/// with the next [`Seq`] and a deadline for its traffic class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SendSequencer {
    next_seq: Seq,
}

/// An outgoing packet stamped by a [`SendSequencer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Outgoing {
    /// The packet's sequence number.
    pub seq: Seq,
    /// The absolute deadline in ms the receiver will hold it until.
    pub deadline_ms: u64,
}

impl SendSequencer {
    /// Builds a sequencer whose first packet carries sequence number `0`.
    pub fn new() -> SendSequencer {
        SendSequencer { next_seq: 0 }
    }

    /// Stamps the next packet of `class` sent at `now_ms`.
    pub fn stamp(&mut self, class: TrafficClass, now_ms: u64) -> Outgoing {
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        Outgoing {
            seq,
            deadline_ms: now_ms.saturating_add(u64::from(class.default_deadline_ms())),
        }
    }

    /// The sequence number the next [`SendSequencer::stamp`] will assign.
    pub fn next_seq(&self) -> Seq {
        self.next_seq
    }
}

impl Default for SendSequencer {
    fn default() -> Self {
        SendSequencer::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(max_packets: usize, max_bytes: usize, window: u64) -> ReorderConfig {
        ReorderConfig::new(max_packets, max_bytes, window)
    }

    fn seqs(batch: &[Released]) -> Vec<Seq> {
        batch.iter().map(|r| r.seq).collect()
    }

    fn expect_delivered(push: Result<Pushed, Reject>) -> Vec<Released> {
        match push {
            Ok(Pushed::Delivered(d)) => d,
            other => panic!("expected delivery, got {other:?}"),
        }
    }

    #[test]
    fn in_order_packets_deliver_immediately() {
        let mut buf = RecvBuffer::new(cfg(8, 128, 16));
        let out = expect_delivered(buf.push_at(0, vec![0], 1_000, 0));
        assert_eq!(seqs(&out), [0]);
        assert_eq!(buf.next_expected(), 1);
        assert_eq!(buf.buffered_packets(), 0);
        assert_eq!(buf.stats().delivered, 1);
    }

    #[test]
    fn an_empty_buffer_polls_to_nothing() {
        let mut buf = RecvBuffer::new(cfg(8, 128, 16));
        assert!(buf.poll(0).is_none());
        assert!(buf.drain(0).is_empty());
        assert_eq!(buf.stats(), Stats::default());
        assert_eq!(buf.lowest_buffered(), None);
    }

    #[test]
    fn out_of_order_packets_release_in_ascending_order() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 64));
        let now = 100;
        assert_eq!(
            buf.push_at(3, vec![3], now + 100, now),
            Ok(Pushed::Buffered)
        );
        assert_eq!(
            buf.push_at(2, vec![2], now + 100, now),
            Ok(Pushed::Buffered)
        );
        assert_eq!(buf.next_expected(), 0);
        // Seq 1 arrives first, filling the gap at 0: nothing releases yet.
        assert_eq!(
            buf.push_at(1, vec![1], now + 100, now),
            Ok(Pushed::Buffered)
        );
        let out = expect_delivered(buf.push_at(0, vec![0], now + 100, now));
        assert_eq!(seqs(&out), [0, 1, 2, 3]);
        assert_eq!(
            buf.push_at(0, vec![0], now + 100, now),
            Err(Reject::Duplicate { seq: 0 })
        );
        assert_eq!(buf.stats().delivered, 4);
        assert_eq!(buf.buffered_packets(), 0);
    }

    #[test]
    fn payloads_survive_the_reorder_buffer() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 64));
        buf.push_at(1, vec![1, 2, 3], 1_000, 0).unwrap();
        let out = expect_delivered(buf.push_at(0, vec![0], 1_000, 0));
        assert_eq!(out[0].payload, vec![0]);
        assert_eq!(out[1].payload, vec![1, 2, 3]);
    }

    #[test]
    fn stale_retransmissions_are_dropped_as_duplicates() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 64));
        buf.push_at(0, vec![0], 1_000, 0).unwrap();
        assert_eq!(
            buf.push_at(0, vec![0], 1_000, 0),
            Err(Reject::Duplicate { seq: 0 })
        );
        // A replayed packet that is still buffered duplicates too.
        buf.push_at(2, vec![2], 1_000, 0).unwrap();
        assert_eq!(
            buf.push_at(2, vec![2], 1_000, 0),
            Err(Reject::Duplicate { seq: 2 })
        );
        assert_eq!(buf.stats().duplicates, 2);
        assert_eq!(buf.stats().dropped, 2);
    }

    #[test]
    fn packets_beyond_the_window_are_rejected_and_counted() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 8));
        assert_eq!(
            buf.push_at(9, vec![9], 1_000, 0),
            Err(Reject::BeyondWindow { seq: 9, window: 8 })
        );
        // The window edge itself is inside.
        assert_eq!(buf.push_at(8, vec![8], 1_000, 0), Ok(Pushed::Buffered));
        assert_eq!(buf.stats().beyond_window, 1);
        assert_eq!(buf.buffered_packets(), 1);
    }

    #[test]
    fn the_window_slides_with_next_expected() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 8));
        buf.push_at(8, vec![8], 1_000, 0).unwrap();
        for s in 0..8u64 {
            expect_delivered(buf.push_at(s, vec![s as u8], 1_000, 0));
        }
        assert_eq!(buf.stats().delivered, 9);
        assert_eq!(buf.next_expected(), 9);
        // Offset 8 from the new head is inside again.
        assert_eq!(buf.push_at(17, vec![17], 1_000, 0), Ok(Pushed::Buffered));
        assert_eq!(
            buf.push_at(18, vec![18], 1_000, 0),
            Err(Reject::BeyondWindow { seq: 18, window: 8 })
        );
    }

    #[test]
    fn far_future_flood_never_enters_the_buffer() {
        let mut buf = RecvBuffer::new(cfg(8, 128, 32));
        for i in 0..200u64 {
            let seq = 33 + i;
            assert_eq!(
                buf.push_at(seq, vec![b'x'; 8], 1_000_000, 0),
                Err(Reject::BeyondWindow { seq, window: 32 })
            );
        }
        assert_eq!(buf.buffered_packets(), 0);
        assert_eq!(buf.buffered_bytes(), 0);
        assert_eq!(buf.high_water_packets(), 0);
        assert_eq!(buf.stats().beyond_window, 200);
    }

    #[test]
    fn all_gap_flood_is_bounded_by_max_packets() {
        let mut buf = RecvBuffer::new(cfg(8, 1024, 4096));
        let mut accepted = 0;
        for i in 1..=200u64 {
            let seq = i * 2; // seq 0 never arrives: every packet sits behind a gap
            match buf.push_at(seq, vec![b'x'; 8], 1_000_000, 0) {
                Ok(Pushed::Buffered) => accepted += 1,
                Ok(Pushed::Delivered(d)) => panic!("gap packets must not deliver: {d:?}"),
                Err(Reject::BufferFull { seq }) => assert!(seq % 2 == 0),
                Err(other) => panic!("unexpected rejection {other:?}"),
            }
            assert!(buf.buffered_packets() <= 8);
            assert!(buf.buffered_bytes() <= 1024);
        }
        assert_eq!(accepted, 8);
        assert_eq!(buf.high_water_packets(), 8);
        assert_eq!(buf.stats().buffer_full, 192);
    }

    #[test]
    fn long_reversed_run_is_bounded_by_max_packets() {
        let mut buf = RecvBuffer::new(cfg(8, 1024, 4096));
        let mut accepted = 0;
        for seq in (1..=200u64).rev() {
            match buf.push_at(seq, vec![b'y'; 8], 1_000_000, 0) {
                Ok(Pushed::Buffered) => accepted += 1,
                Ok(Pushed::Delivered(d)) => panic!("gap packets must not deliver: {d:?}"),
                Err(Reject::BufferFull { .. }) => {}
                Err(other) => panic!("unexpected rejection {other:?}"),
            }
            assert!(buf.buffered_packets() <= 8);
            assert!(buf.buffered_bytes() <= 1024);
        }
        assert_eq!(accepted, 8);
        assert_eq!(buf.high_water_packets(), 8);
    }

    #[test]
    fn big_payload_flood_is_bounded_by_max_bytes() {
        let mut buf = RecvBuffer::new(cfg(64, 100, 4096));
        let mut accepted = 0;
        for i in 1..=40u64 {
            let seq = i * 2;
            match buf.push_at(seq, vec![b'z'; 8], 1_000_000, 0) {
                Ok(Pushed::Buffered) => accepted += 1,
                Ok(Pushed::Delivered(d)) => panic!("gap packets must not deliver: {d:?}"),
                Err(Reject::BufferFull { .. }) => {}
                Err(other) => panic!("unexpected rejection {other:?}"),
            }
            assert!(buf.buffered_bytes() <= 100);
        }
        assert_eq!(accepted, 12); // 12 * 8 = 96 bytes fit, the 13th would overflow
        assert_eq!(buf.buffered_bytes(), 96);
        assert_eq!(buf.high_water_bytes(), 96);
        // A payload larger than the whole buffer is always rejected.
        assert_eq!(
            buf.push_at(999, vec![b'w'; 101], 1_000_000, 0),
            Err(Reject::BufferFull { seq: 999 })
        );
    }

    #[test]
    fn high_water_marks_track_the_peak_and_never_shrink() {
        let mut buf = RecvBuffer::new(cfg(4, 1024, 64));
        for s in [3u64, 1, 4] {
            assert_eq!(buf.push_at(s, vec![0; 10], 1_000, 0), Ok(Pushed::Buffered));
        }
        assert_eq!(buf.high_water_packets(), 3);
        assert_eq!(buf.high_water_bytes(), 30);
        // Drain the buffer completely: 0, then the 1 it unblocks, then 2
        // unblocks 3 and 4.
        expect_delivered(buf.push_at(0, vec![0], 1_000, 0));
        let out = expect_delivered(buf.push_at(2, vec![2], 1_000, 0));
        assert_eq!(seqs(&out), [2, 3, 4]);
        assert_eq!(buf.buffered_packets(), 0);
        assert_eq!(buf.buffered_bytes(), 0);
        assert_eq!(buf.high_water_packets(), 3);
        assert_eq!(buf.high_water_bytes(), 30);
    }

    #[test]
    fn expired_buffered_packets_are_dropped_and_never_delivered_late() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 64));
        // Seq 0 is lost in transit; seq 1 has a 50 ms deadline.
        buf.push_at(1, vec![1], 50, 0).unwrap();
        buf.push_at(2, vec![2], 5_000, 0).unwrap();
        assert!(buf.poll(49).is_none());
        assert_eq!(buf.buffered_packets(), 2);
        // At t=50 the audio packet is past its deadline; the gap is
        // abandoned and the bulk packet behind it releases.
        let out = buf.poll(50).expect("bulk packet should release");
        assert_eq!(out.seq, 2);
        assert_eq!(buf.stats().expired, 1);
        assert_eq!(buf.stats().lost, 2); // positions 0 and 1
        assert_eq!(buf.next_expected(), 3); // seq 2 was delivered by the poll
        assert!(buf.poll(5_000).is_none());
        assert_eq!(buf.stats().delivered, 1);
    }

    #[test]
    fn a_packet_arriving_past_its_deadline_is_never_buffered() {
        let mut buf = RecvBuffer::new(cfg(16, 1024, 64));
        buf.push_at(2, vec![2], 10_000, 0).unwrap();
        // Seq 1 shows up at t=200 carrying a deadline of t=100.
        assert_eq!(
            buf.push_at(1, vec![1], 100, 200),
            Err(Reject::DeadlineExceeded { seq: 1 })
        );
        assert_eq!(buf.buffered_packets(), 1);
        assert_eq!(buf.stats().expired, 1);
        // Its deadline passing does not abandon the gap: the buffered
        // packet is still within its own deadline.
        assert_eq!(buf.next_expected(), 0);
    }

    #[test]
    fn audio_deadline_expires_before_bulk_under_one_clock() {
        let mut send = SendSequencer::new();
        let mut buf = RecvBuffer::new(cfg(16, 4096, 4096));
        // Seq 0 is lost; audio at 1 and bulk at 2 share the same clock.
        let lost = send.stamp(TrafficClass::Audio, 0);
        let audio = send.stamp(TrafficClass::Audio, 0);
        let bulk = send.stamp(TrafficClass::Bulk, 0);
        assert_eq!(
            (lost.seq, audio.seq, bulk.seq),
            (0, 1, 2),
            "the sequencer assigns ascending u64 seqs"
        );
        assert_eq!(audio.deadline_ms, 50);
        assert_eq!(bulk.deadline_ms, 5_000);

        assert_eq!(
            buf.push(audio.seq, vec![1], TrafficClass::Audio, 0),
            Ok(Pushed::Buffered)
        );
        assert_eq!(
            buf.push(bulk.seq, vec![2], TrafficClass::Bulk, 0),
            Ok(Pushed::Buffered)
        );
        assert!(buf.poll(49).is_none());
        let out = buf.poll(50).expect("bulk should outlive audio's deadline");
        assert_eq!(out.seq, bulk.seq);
        assert_eq!(buf.stats().expired, 1);
        assert_eq!(buf.next_expected(), 3);
        assert_eq!(buf.stats().delivered, 1);
    }

    #[test]
    fn send_sequencer_assigns_ascending_seqs_and_class_deadlines() {
        let mut send = SendSequencer::new();
        let a = send.stamp(TrafficClass::Audio, 1_000);
        let b = send.stamp(TrafficClass::Bulk, 1_000);
        assert_eq!(a.seq, 0);
        assert_eq!(b.seq, 1);
        assert_eq!(a.deadline_ms, 1_050);
        assert_eq!(b.deadline_ms, 6_000);
        assert_eq!(send.next_seq(), 2);
        assert_eq!(SendSequencer::default(), SendSequencer::new());
    }

    #[test]
    fn identical_input_gives_identical_output_and_instances_stay_independent() {
        // Replays seqs 0..=3 with one gap; seq 2 carries a short deadline
        // so its loss lets the traffic behind the abandoned gap release.
        fn scripted(gap: Seq) -> (Vec<Seq>, Stats, usize, usize) {
            let mut send = SendSequencer::new();
            let mut buf = RecvBuffer::new(cfg(8, 256, 16));
            let mut delivered = Vec::new();
            for _ in 0..4 {
                let packet = send.stamp(TrafficClass::VideoKey, 0);
                if packet.seq == gap {
                    continue; // lost in transit
                }
                let deadline_ms = if packet.seq == 2 { 100 } else { 5_000 };
                if let Ok(Pushed::Delivered(batch)) =
                    buf.push_at(packet.seq, vec![packet.seq as u8], deadline_ms, 0)
                {
                    delivered.extend(seqs(&batch));
                }
            }
            delivered.extend(seqs(&buf.drain(150)));
            (
                delivered,
                buf.stats(),
                buf.high_water_packets(),
                buf.high_water_bytes(),
            )
        }

        assert_eq!(scripted(0), scripted(0));
        assert_ne!(scripted(0), scripted(1));
        // gap 0: seq 2 expires, the gap collapses onto seq 1, which releases
        assert_eq!(scripted(0).0, [1]);
        // gap 1: seq 0 delivers at once, seq 2 expires, seq 3 releases
        assert_eq!(scripted(1).0, [0, 3]);

        // Two buffers never share state: feeding one leaves the other
        // untouched.
        let mut a = RecvBuffer::new(cfg(8, 256, 16));
        let b = RecvBuffer::new(cfg(8, 256, 16));
        a.push_at(1, vec![1], 5_000, 0).unwrap();
        assert_eq!(b.stats(), Stats::default());
        assert_eq!(b.next_expected(), 0);
        assert_eq!(b.config(), a.config());
    }

    #[test]
    fn accounting_holds_across_a_mixed_script() {
        let mut buf = RecvBuffer::new(cfg(3, 64, 16));
        buf.push_at(1, vec![1], 1_000, 0).unwrap(); // buffered
        buf.push_at(1, vec![1], 1_000, 0).unwrap_err(); // duplicate
        buf.push_at(99, vec![9], 1_000, 0).unwrap_err(); // beyond window
        buf.push_at(3, vec![3], 1_000, 0).unwrap(); // buffered
        buf.push_at(5, vec![5], 1_000, 0).unwrap(); // buffered: now at max_packets
        buf.push_at(7, vec![7], 1_000, 0).unwrap_err(); // buffer full
        assert_eq!(
            seqs(&expect_delivered(buf.push_at(0, vec![0], 1_000, 0))),
            [0, 1]
        );
        assert_eq!(
            seqs(&expect_delivered(buf.push_at(2, vec![2], 1_000, 0))),
            [2, 3]
        );
        // The deadline of seq 5 passes while the gap at 4 still blocks.
        assert!(buf.drain(2_000).is_empty());
        assert_eq!(buf.stats().expired, 1);
        assert_eq!(buf.stats().lost, 2); // positions 4 and 5
        assert_eq!(
            seqs(&expect_delivered(buf.push_at(6, vec![6], 1_000, 2_000))),
            [6]
        );

        assert_eq!(buf.stats().pushed, 9);
        assert_eq!(buf.stats().delivered, 5);
        assert_eq!(buf.stats().dropped, 4);
        assert_eq!(buf.stats().duplicates, 1);
        assert_eq!(buf.stats().beyond_window, 1);
        assert_eq!(buf.stats().buffer_full, 1);
        assert_eq!(buf.stats().expired, 1);
        assert_eq!(buf.stats().dropped_total(), 4);
        assert_eq!(buf.buffered_packets(), 0);
        assert_eq!(buf.next_expected(), 7);
        assert_eq!(
            buf.stats().delivered + buf.stats().dropped + buf.buffered_packets() as u64,
            buf.stats().pushed
        );
    }

    /// xorshift64*: a tiny deterministic PRNG so the invariant fuzz needs
    /// no external crate.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, bound: u64) -> u64 {
            self.next_u64() % bound
        }
    }

    /// Asserts every structural invariant of `buf` at one instant.
    fn check(buf: &RecvBuffer, config: &ReorderConfig) {
        let s = buf.stats();
        assert_eq!(
            s.delivered + s.dropped + buf.buffered_packets() as u64,
            s.pushed,
            "delivered + dropped + buffered must equal pushed"
        );
        assert_eq!(s.dropped, s.dropped_total(), "drop reasons must add up");
        assert!(buf.buffered_packets() <= config.max_packets);
        assert!(buf.buffered_bytes() <= config.max_bytes);
        assert!(buf.high_water_packets() <= config.max_packets);
        assert!(buf.high_water_bytes() <= config.max_bytes);
        assert!(buf.high_water_packets() >= buf.buffered_packets());
        assert!(buf.high_water_bytes() >= buf.buffered_bytes());
        if let Some(lowest) = buf.lowest_buffered() {
            assert!(
                lowest >= buf.next_expected(),
                "buffered seqs sit at or above next_expected"
            );
        }
    }

    /// Records a delivery batch: strictly ascending, never repeating and
    /// never after the packet's deadline.
    fn record(
        delivered: &mut Vec<Seq>,
        deadlines: &HashMap<Seq, u64>,
        batch: &[Released],
        now: u64,
    ) {
        for packet in batch {
            assert!(
                delivered.last().map_or(true, |&last| packet.seq > last),
                "delivered seqs must ascend: {} after {:?}",
                packet.seq,
                delivered.last()
            );
            let deadline = deadlines
                .get(&packet.seq)
                .unwrap_or_else(|| panic!("seq {} was delivered but never pushed", packet.seq));
            assert!(
                *deadline > now,
                "seq {} delivered late: deadline {} <= now {}",
                packet.seq,
                deadline,
                now
            );
            delivered.push(packet.seq);
        }
    }

    #[test]
    fn pseudo_random_traffic_maintains_every_invariant() {
        const ROUNDS: u64 = 32;
        const OPS: u64 = 400;
        let config = cfg(24, 512, 96);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

        for round in 0..ROUNDS {
            let mut buf = RecvBuffer::new(config);
            let mut now = round * 7_000;
            let mut deadlines: HashMap<Seq, u64> = HashMap::new();
            let mut delivered: Vec<Seq> = Vec::new();

            for _ in 0..OPS {
                let prev_next = buf.next_expected();
                let roll = rng.below(100);
                if roll < 55 {
                    // A live packet: usually inside the window, sometimes
                    // past it.
                    let offset = rng.below(config.window + 24);
                    let seq = prev_next + offset;
                    let len = 1 + rng.below(32) as usize;
                    let deadline = now + 1 + rng.below(400);
                    match buf.push_at(seq, vec![b'p'; len], deadline, now) {
                        // Record the deadline only for accepted pushes: the
                        // buffer holds exactly this copy's deadline, and a
                        // seq accepted again after its gap was abandoned is
                        // a fresh copy with a fresh deadline.
                        Ok(outcome) => {
                            deadlines.insert(seq, deadline);
                            if let Pushed::Delivered(batch) = outcome {
                                record(&mut delivered, &deadlines, &batch, now);
                            }
                        }
                        Err(_) => {}
                    }
                } else if roll < 65 {
                    // A stale retransmission from below the head.
                    if prev_next > 0 {
                        let back = 1 + rng.below(8);
                        let seq = prev_next.saturating_sub(back);
                        let deadline = now + 1 + rng.below(400);
                        assert!(matches!(
                            buf.push_at(seq, vec![b's'], deadline, now),
                            Err(Reject::Duplicate { .. })
                        ));
                    }
                } else if roll < 75 {
                    // A replay of something already buffered.
                    if let Some(seq) = buf.lowest_buffered() {
                        let deadline = now + 1 + rng.below(400);
                        assert!(matches!(
                            buf.push_at(seq, vec![b'r'], deadline, now),
                            Err(Reject::Duplicate { .. })
                        ));
                    }
                } else if roll < 90 {
                    now += rng.below(60);
                    if let Some(packet) = buf.poll(now) {
                        record(&mut delivered, &deadlines, &[packet], now);
                    }
                } else {
                    now += rng.below(60);
                    let batch = buf.drain(now);
                    record(&mut delivered, &deadlines, &batch, now);
                }
                assert!(
                    buf.next_expected() >= prev_next,
                    "next_expected must never move backwards"
                );
                check(&buf, &config);
            }

            // Let every deadline pass: the buffer must empty out, nothing
            // may be delivered late and every push must be accounted for.
            now += 1_000_000;
            let batch = buf.drain(now);
            record(&mut delivered, &deadlines, &batch, now);
            check(&buf, &config);
            assert_eq!(buf.buffered_packets(), 0, "round {round} buffered forever");
            let s = buf.stats();
            assert_eq!(s.delivered + s.dropped, s.pushed);
        }
    }
}
