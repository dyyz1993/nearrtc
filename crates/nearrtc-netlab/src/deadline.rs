//! Deadline-aware retransmission over the reliability layer of
//! [`nearrtc_core`] — issue 27, the retransmission half that
//! [`crate`] issue 25/26's sequencing and reorder work left open.
//!
//! The reliability layer stamps every outgoing packet with an absolute
//! deadline ([`TrafficClass::default_deadline_ms`], or an explicit one
//! via [`nearrtc_core::RecvBuffer::push_at`]) and drops whatever
//! expires on the receive side. What it does not answer is the send-side
//! question this module answers: a packet was lost — do we resend it, or
//! has its deadline already made the resend pointless?
//!
//! [`DeadlineRtx`] decides. The rule is arithmetic on three numbers, all
//! supplied by the caller:
//!
//! - `now_ms >= deadline_ms` — the deadline has passed; a resend can
//!   never be delivered on time. Never retransmit. Counted as
//!   [`AbandonReason::DeadlinePassed`].
//! - the remaining time is below one estimated RTT (plus an optional
//!   safety margin) — a resend issued now cannot arrive by the
//!   deadline, because it needs the RTT just to come back. Abandon.
//!   Counted as [`AbandonReason::NoTimeForRtt`].
//! - otherwise the resend can still make it: [`RtxDecision::Retransmit`].
//!
//! The boundary is inclusive on the deliverable side, matching the
//! simulator's own packet ledger (`arrival <= deadline` is delivered):
//! a resend whose estimated arrival equals the deadline exactly is
//! still scheduled. An optional [`DeadlineRtx::with_safety_margin_ms`]
//! widens the abandon side for lossy paths where the RTT estimate is
//! optimistic.
//!
//! Like the reliability layer it builds on, the module is pure logic:
//! no clock, no I/O, no global state, no unsafe code. Every decision
//! names its packet, its deadline and its own `now_ms`; abandoned
//! packets are counted on the [`DeadlineRtx`] instance, so a run's
//! abandon total is part of the deterministic output rather than an
//! aside.

use core::fmt;

use nearrtc_core::TrafficClass;

/// What a lost packet's deadline allows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RtxDecision {
    /// A resend issued now can still arrive by the deadline.
    Retransmit,
    /// Give up on the packet; the reason says which bound failed.
    Abandon(AbandonReason),
}

impl RtxDecision {
    /// Whether the decision is [`RtxDecision::Retransmit`].
    pub fn is_retransmit(self) -> bool {
        self == RtxDecision::Retransmit
    }

    /// Whether the decision is an abandon.
    pub fn is_abandon(self) -> bool {
        matches!(self, RtxDecision::Abandon(_))
    }
}

impl fmt::Display for RtxDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RtxDecision::Retransmit => f.write_str("retransmit"),
            RtxDecision::Abandon(reason) => write!(f, "abandon ({reason})"),
        }
    }
}

/// Why a lost packet was abandoned instead of retransmitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AbandonReason {
    /// The deadline has already passed at `now_ms`: the packet is
    /// useless to the receiver whatever the network does now.
    DeadlinePassed,
    /// The deadline is still ahead, but closer than one estimated RTT
    /// (plus the configured safety margin): a resend cannot arrive in
    /// time.
    NoTimeForRtt,
}

impl fmt::Display for AbandonReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AbandonReason::DeadlinePassed => f.write_str("deadline_passed"),
            AbandonReason::NoTimeForRtt => f.write_str("no_time_for_rtt"),
        }
    }
}

/// Deadline-aware retransmission policy over the reliability layer,
/// with the abandon counters a run reports.
///
/// One instance counts one stream's decisions; clone it to start a
/// fresh ledger, and feed every lost packet through
/// [`DeadlineRtx::decide`] exactly once at the moment its loss is
/// detected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeadlineRtx {
    safety_margin_ms: u32,
    retransmits: u64,
    abandoned_expired: u64,
    abandoned_too_late: u64,
}

impl DeadlineRtx {
    /// Builds the policy with no safety margin: a resend is scheduled
    /// whenever its estimated arrival lands at or before the deadline.
    pub fn new() -> DeadlineRtx {
        DeadlineRtx {
            safety_margin_ms: 0,
            retransmits: 0,
            abandoned_expired: 0,
            abandoned_too_late: 0,
        }
    }

    /// Builds the policy with `margin_ms` of headroom: the remaining
    /// time must exceed one estimated RTT by `margin_ms` before a
    /// resend is scheduled.
    pub fn with_safety_margin_ms(margin_ms: u32) -> DeadlineRtx {
        DeadlineRtx {
            safety_margin_ms: margin_ms,
            ..DeadlineRtx::new()
        }
    }

    /// Decides for one lost packet: `deadline_ms` is the packet's
    /// absolute deadline, `now_ms` the (fixed, caller-supplied) time
    /// the loss was detected, and `estimated_rtt_ms` the current RTT
    /// estimate a resend would need to come back within.
    ///
    /// The decision is counted before it is returned.
    pub fn decide(&mut self, deadline_ms: u64, now_ms: u64, estimated_rtt_ms: u32) -> RtxDecision {
        if now_ms >= deadline_ms {
            self.abandoned_expired += 1;
            return RtxDecision::Abandon(AbandonReason::DeadlinePassed);
        }
        let remaining_ms = deadline_ms - now_ms;
        let needed_ms = u64::from(estimated_rtt_ms) + u64::from(self.safety_margin_ms);
        if remaining_ms < needed_ms {
            self.abandoned_too_late += 1;
            return RtxDecision::Abandon(AbandonReason::NoTimeForRtt);
        }
        self.retransmits += 1;
        RtxDecision::Retransmit
    }

    /// Decides for a lost packet whose deadline is the class default:
    /// `sent_ms + TrafficClass::default_deadline_ms()`, the same
    /// deadline [`nearrtc_core::SendSequencer::stamp`] puts on the
    /// outgoing packet.
    pub fn decide_for_class(
        &mut self,
        class: TrafficClass,
        sent_ms: u64,
        now_ms: u64,
        estimated_rtt_ms: u32,
    ) -> RtxDecision {
        let deadline_ms = sent_ms.saturating_add(u64::from(class.default_deadline_ms()));
        self.decide(deadline_ms, now_ms, estimated_rtt_ms)
    }

    /// The configured safety margin.
    pub fn safety_margin_ms(&self) -> u32 {
        self.safety_margin_ms
    }

    /// Resends scheduled so far.
    pub fn retransmits(&self) -> u64 {
        self.retransmits
    }

    /// Abandons where the deadline had already passed.
    pub fn abandoned_expired(&self) -> u64 {
        self.abandoned_expired
    }

    /// Abandons where no resend could have arrived in time.
    pub fn abandoned_too_late(&self) -> u64 {
        self.abandoned_too_late
    }

    /// Abandoned packets in total: the two reasons above, which are the
    /// only outcomes that are not a [`RtxDecision::Retransmit`].
    pub fn abandoned(&self) -> u64 {
        self.abandoned_expired + self.abandoned_too_late
    }

    /// Every decision ever counted: retransmits and abandons add up to
    /// it.
    pub fn decided(&self) -> u64 {
        self.retransmits + self.abandoned()
    }
}

impl Default for DeadlineRtx {
    fn default() -> Self {
        DeadlineRtx::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_is_never_retransmitted_at_or_after_its_deadline() {
        let mut rtx = DeadlineRtx::new();
        let deadline = 1_000;
        assert_eq!(
            rtx.decide(deadline, 999, 0),
            RtxDecision::Retransmit,
            "before the deadline a resend is still possible"
        );
        assert_eq!(
            rtx.decide(deadline, 1_000, 0),
            RtxDecision::Abandon(AbandonReason::DeadlinePassed),
            "at the deadline the packet has expired"
        );
        assert_eq!(
            rtx.decide(deadline, 1_001, 0),
            RtxDecision::Abandon(AbandonReason::DeadlinePassed),
        );
        assert_eq!(
            rtx.decide(deadline, 5_000, 0),
            RtxDecision::Abandon(AbandonReason::DeadlinePassed),
        );
        assert_eq!(rtx.retransmits(), 1);
        assert_eq!(rtx.abandoned_expired(), 3);
        assert_eq!(rtx.abandoned_too_late(), 0);
        assert_eq!(rtx.abandoned(), 3);
        assert_eq!(rtx.decided(), 4);
    }

    #[test]
    fn a_resend_needs_one_rtt_of_headroom() {
        let mut rtx = DeadlineRtx::new();
        let deadline = 1_000;
        // Remaining == RTT: the resend arrives exactly at the deadline,
        // which the simulator's ledger still counts as delivered.
        assert_eq!(rtx.decide(deadline, 700, 300), RtxDecision::Retransmit);
        // Remaining just under the RTT: the resend is too late.
        assert_eq!(
            rtx.decide(deadline, 701, 300),
            RtxDecision::Abandon(AbandonReason::NoTimeForRtt)
        );
        // Remaining comfortably above the RTT.
        assert_eq!(rtx.decide(deadline, 0, 300), RtxDecision::Retransmit);
        assert_eq!(rtx.retransmits(), 2);
        assert_eq!(rtx.abandoned_too_late(), 1);
        assert_eq!(rtx.abandoned_expired(), 0);
        assert_eq!(rtx.abandoned(), 1);
    }

    #[test]
    fn the_safety_margin_widens_the_abandon_side() {
        let mut rtx = DeadlineRtx::with_safety_margin_ms(50);
        assert_eq!(rtx.safety_margin_ms(), 50);
        let deadline = 1_000;
        // Remaining == RTT + margin exactly (350 ms): still a resend.
        assert_eq!(rtx.decide(deadline, 650, 300), RtxDecision::Retransmit);
        // One millisecond less headroom: abandoned.
        assert_eq!(
            rtx.decide(deadline, 651, 300),
            RtxDecision::Abandon(AbandonReason::NoTimeForRtt)
        );
        assert_eq!(DeadlineRtx::new().safety_margin_ms(), 0);
        assert_eq!(
            DeadlineRtx::default(),
            DeadlineRtx::new(),
            "the default policy carries no margin"
        );
    }

    #[test]
    fn a_fixed_clock_sweep_never_schedules_a_resend_past_the_deadline() {
        let deadline = 1_000;
        let rtt = 300;
        let mut rtx = DeadlineRtx::new();
        for now_ms in 0..=2_000u64 {
            let decision = rtx.decide(deadline, now_ms, rtt);
            if let RtxDecision::Retransmit = decision {
                assert!(
                    now_ms < deadline,
                    "no resend may be scheduled at or past the deadline (now {now_ms})"
                );
                assert!(
                    now_ms + u64::from(rtt) <= deadline,
                    "a scheduled resend must arrive by the deadline \
                     (now {now_ms} + rtt {rtt} > {deadline})"
                );
            }
        }
        // The sweep exercised both outcomes: the early ticks retransmit,
        // everything from the deadline on abandons as expired.
        assert_eq!(
            rtx.retransmits(),
            deadline - u64::from(rtt) + 1,
            "now 0..=700"
        );
        assert_eq!(
            rtx.abandoned_expired(),
            2_000 - deadline + 1,
            "now 1000..=2000"
        );
        assert_eq!(
            rtx.abandoned_too_late(),
            u64::from(rtt) - 1,
            "now 701..=999"
        );
        assert_eq!(
            rtx.abandoned(),
            rtx.abandoned_expired() + rtx.abandoned_too_late()
        );
    }

    #[test]
    fn class_deadlines_are_the_sequencer_stamps_deadlines() {
        let mut rtx = DeadlineRtx::new();
        // Audio stamped at 1_000 carries deadline 1_050; detected lost
        // at 1_040 with a 20 ms RTT estimate, no resend fits.
        assert_eq!(
            rtx.decide_for_class(TrafficClass::Audio, 1_000, 1_040, 20),
            RtxDecision::Abandon(AbandonReason::NoTimeForRtt)
        );
        // The same packet detected lost at 1_000 is worth one resend.
        assert_eq!(
            rtx.decide_for_class(TrafficClass::Audio, 1_000, 1_000, 20),
            RtxDecision::Retransmit
        );
        // Bulk tolerates 5 s: a resend detected a full second late and
        // needing 200 ms still makes it.
        assert_eq!(
            rtx.decide_for_class(TrafficClass::Bulk, 1_000, 2_000, 200),
            RtxDecision::Retransmit
        );
        assert_eq!(rtx.retransmits(), 2);
        assert_eq!(rtx.abandoned(), 1);
    }

    #[test]
    fn identical_decisions_are_deterministic_and_ledgers_are_independent() {
        let script = |rtt: u32| {
            let mut rtx = DeadlineRtx::with_safety_margin_ms(10);
            let mut decisions = Vec::new();
            for now_ms in [0u64, 400, 800, 990, 1_000, 1_200] {
                decisions.push(rtx.decide(1_000, now_ms, rtt));
            }
            (decisions, rtx.clone())
        };
        let (a, ledger_a) = script(100);
        let (b, ledger_b) = script(100);
        assert_eq!(a, b);
        assert_eq!(ledger_a, ledger_b);
        // A different RTT changes the abandon band deterministically.
        let (c, ledger_c) = script(400);
        assert_ne!(a, c);
        assert!(ledger_c.abandoned() > ledger_a.abandoned());
        // Counters live on the instance: a fresh one starts at zero.
        assert_eq!(DeadlineRtx::new().decided(), 0);
        assert_eq!(RtxDecision::Retransmit.to_string(), "retransmit");
        assert_eq!(
            RtxDecision::Abandon(AbandonReason::DeadlinePassed).to_string(),
            "abandon (deadline_passed)"
        );
        assert_eq!(
            RtxDecision::Abandon(AbandonReason::NoTimeForRtt).to_string(),
            "abandon (no_time_for_rtt)"
        );
        assert!(RtxDecision::Retransmit.is_retransmit());
        assert!(RtxDecision::Abandon(AbandonReason::DeadlinePassed).is_abandon());
        assert!(!RtxDecision::Retransmit.is_abandon());
    }

    #[test]
    fn every_lost_packet_of_a_scripted_stream_is_accounted_for() {
        // A screen-scroll-like burst: 32 packets from t=4000, one every
        // 16 ms, audio-class deadlines, an RTT estimate of 40 ms, and a
        // loss detected one RTT after sending.
        let mut rtx = DeadlineRtx::new();
        let mut decisions = Vec::new();
        for k in 0..32u64 {
            let sent_ms = 4_000 + k * 16;
            let lost_detected_ms = sent_ms + 40;
            decisions.push(rtx.decide_for_class(
                TrafficClass::VideoDelta,
                sent_ms,
                lost_detected_ms,
                40,
            ));
        }
        // Deadline = sent + 100; detected at sent + 40 with rtt 40:
        // remaining == 60 >= 40, so every packet gets its resend.
        assert!(decisions.iter().all(|d| d.is_retransmit()));
        assert_eq!(rtx.decided() as usize, decisions.len());
        assert_eq!(rtx.abandoned(), 0);
        // The same burst under a 100 ms detection delay: deadline is
        // sent + 100, so detection at sent + 100 is already expired.
        let mut late = DeadlineRtx::new();
        for k in 0..32u64 {
            let sent_ms = 4_000 + k * 16;
            let decision =
                late.decide_for_class(TrafficClass::VideoDelta, sent_ms, sent_ms + 100, 40);
            assert_eq!(
                decision,
                RtxDecision::Abandon(AbandonReason::DeadlinePassed),
                "at the deadline nothing may be scheduled"
            );
        }
        assert_eq!(late.retransmits(), 0);
        assert_eq!(late.abandoned_expired(), 32);
        assert_eq!(late.abandoned(), late.abandoned_expired());
    }
}
