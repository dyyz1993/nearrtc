//! Real UDP packet path for the reliability layer and deadline-aware
//! retransmission.
//!
//! This is a lab path, not a production transport: two localhost sockets
//! exchange sequenced datagrams, the receiver deduplicates and reorders
//! through [`nearrtc_core::RecvBuffer`], and a detected gap is either
//! retransmitted or abandoned by [`crate::deadline::DeadlineRtx`]. Time is
//! an explicit millisecond counter supplied by the caller of the codec;
//! the socket loop uses a monotonic start instant only to stamp packets.

use std::collections::BTreeMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use nearrtc_core::{RecvBuffer, ReorderConfig, SendSequencer, TrafficClass};

use crate::deadline::{DeadlineRtx, RtxDecision};

/// Wire magic for one NearRTC lab datagram.
pub const MAGIC: &[u8; 4] = b"NRTC";

/// Fixed header length: magic, seq, deadline, class, flags, payload length.
pub const HEADER_LEN: usize = 4 + 8 + 8 + 1 + 1 + 2;

/// Flags bit 0: this datagram is a retransmission.
pub const FLAG_RETRANSMIT: u8 = 0b01;
/// Flags bit 1: this datagram is a path probe. The payload is echoed back
/// byte-for-byte by the lab echo server so the sender can measure a round
/// trip; [`Datagram::probe`] datagrams carry an 8-byte nonce as payload.
pub const FLAG_PROBE: u8 = 0b10;

/// One decoded lab datagram.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Datagram {
    /// Send sequence number.
    pub seq: u64,
    /// Absolute deadline in milliseconds on the run clock.
    pub deadline_ms: u64,
    /// Traffic class wire value.
    pub class: u8,
    /// True when this datagram is a retransmission.
    pub retransmit: bool,
    /// True when this datagram is a path probe to be echoed verbatim.
    pub probe: bool,
    /// Payload bytes.
    pub payload: Vec<u8>,
}

/// Why a datagram could not be decoded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// Fewer bytes than the fixed header.
    Truncated,
    /// Magic bytes did not match [`MAGIC`].
    BadMagic,
    /// Payload length does not match the remaining bytes.
    BadLength,
}

impl Datagram {
    /// Encodes the datagram as one UDP payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut flags = 0u8;
        if self.retransmit {
            flags |= FLAG_RETRANSMIT;
        }
        if self.probe {
            flags |= FLAG_PROBE;
        }
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.deadline_ms.to_be_bytes());
        out.push(self.class);
        out.push(flags);
        out.extend_from_slice(&(self.payload.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Decodes one UDP payload.
    pub fn decode(bytes: &[u8]) -> Result<Datagram, DecodeError> {
        if bytes.len() < HEADER_LEN {
            return Err(DecodeError::Truncated);
        }
        if &bytes[..4] != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        let seq = u64::from_be_bytes(bytes[4..12].try_into().unwrap());
        let deadline_ms = u64::from_be_bytes(bytes[12..20].try_into().unwrap());
        let class = bytes[20];
        let flags = bytes[21];
        let retransmit = flags & FLAG_RETRANSMIT != 0;
        let probe = flags & FLAG_PROBE != 0;
        let len = u16::from_be_bytes(bytes[22..24].try_into().unwrap()) as usize;
        if bytes.len() != HEADER_LEN + len {
            return Err(DecodeError::BadLength);
        }
        Ok(Datagram {
            seq,
            deadline_ms,
            class,
            retransmit,
            probe,
            payload: bytes[HEADER_LEN..].to_vec(),
        })
    }
}

/// Outcome of one localhost UDP reliability run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UdpPathReport {
    /// Packets the sender stamped.
    pub sent: u64,
    /// Packets the receiver delivered in order.
    pub delivered: u64,
    /// Retransmissions the deadline policy scheduled.
    pub retransmits: u64,
    /// Losses the deadline policy abandoned.
    pub abandoned: u64,
    /// Duplicate datagrams the receiver rejected.
    pub duplicates: u64,
}

/// Runs a localhost UDP exchange of `count` audio packets.
///
/// `drop_seq` names one sequence number that is withheld on the first
/// send so the receiver sees a gap. The sender then applies
/// [`DeadlineRtx`] and retransmits only when the deadline still allows it.
pub fn run_localhost(count: u64, drop_seq: Option<u64>) -> io::Result<UdpPathReport> {
    let receiver = UdpSocket::bind("127.0.0.1:0")?;
    receiver.set_read_timeout(Some(Duration::from_millis(200)))?;
    let sender = UdpSocket::bind("127.0.0.1:0")?;
    let dest = receiver.local_addr()?;
    let start = Instant::now();
    let now_ms = |start: Instant| start.elapsed().as_millis() as u64;

    let mut sequencer = SendSequencer::new();
    let mut outstanding: BTreeMap<u64, Datagram> = BTreeMap::new();
    for _ in 0..count {
        // Bulk tolerates a multi-second deadline, so a receive timeout can
        // still retransmit before the packet expires.
        let stamped = sequencer.stamp(TrafficClass::Bulk, now_ms(start));
        let datagram = Datagram {
            seq: stamped.seq,
            deadline_ms: stamped.deadline_ms,
            class: 4,
            retransmit: false,
            probe: false,
            payload: format!("pkt-{}", stamped.seq).into_bytes(),
        };
        if drop_seq != Some(datagram.seq) {
            sender.send_to(&datagram.encode(), dest)?;
        }
        outstanding.insert(datagram.seq, datagram);
    }

    let mut buffer = RecvBuffer::new(ReorderConfig::default());
    let mut delivered = 0u64;
    let mut duplicates = 0u64;
    let mut rtx = DeadlineRtx::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut buf = [0u8; 2048];

    while Instant::now() < deadline && delivered < count {
        match receiver.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(datagram) = Datagram::decode(&buf[..n]) {
                    match buffer.push_at(
                        datagram.seq,
                        datagram.payload,
                        datagram.deadline_ms,
                        now_ms(start),
                    ) {
                        Ok(nearrtc_core::Pushed::Delivered(released)) => {
                            delivered += released.len() as u64;
                            for packet in released {
                                outstanding.remove(&packet.seq);
                            }
                        }
                        Ok(nearrtc_core::Pushed::Buffered) => {}
                        Err(nearrtc_core::Reject::Duplicate { .. }) => duplicates += 1,
                        Err(_) => {}
                    }
                    let _ = from;
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                if let Some(missing) = outstanding.keys().next().copied() {
                    if let Some(packet) = outstanding.get(&missing).cloned() {
                        let decision = rtx.decide(packet.deadline_ms, now_ms(start), 20);
                        if decision == RtxDecision::Retransmit {
                            let mut retry = packet;
                            retry.retransmit = true;
                            sender.send_to(&retry.encode(), dest)?;
                        } else {
                            outstanding.remove(&missing);
                        }
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }

    Ok(UdpPathReport {
        sent: count,
        delivered,
        retransmits: rtx.retransmits(),
        abandoned: rtx.abandoned(),
        duplicates,
    })
}

/// Bind address helper kept for the CLI.
pub fn loopback_any() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datagram_round_trips() {
        let datagram = Datagram {
            seq: 7,
            deadline_ms: 50,
            class: 1,
            retransmit: true,
            probe: false,
            payload: b"hello".to_vec(),
        };
        assert_eq!(Datagram::decode(&datagram.encode()).unwrap(), datagram);
        assert_eq!(Datagram::decode(b"nope"), Err(DecodeError::Truncated));
        let mut bad = datagram.encode();
        bad[0] = b'X';
        assert_eq!(Datagram::decode(&bad), Err(DecodeError::BadMagic));
    }

    #[test]
    fn probe_datagram_round_trips_and_keeps_flags_apart() {
        let probe = Datagram {
            seq: 42,
            deadline_ms: 0,
            class: 0,
            retransmit: false,
            probe: true,
            payload: 0x0102_0304_0506_0708u64.to_be_bytes().to_vec(),
        };
        let decoded = Datagram::decode(&probe.encode()).unwrap();
        assert_eq!(decoded, probe);
        assert!(decoded.probe);
        assert!(!decoded.retransmit);
        // Both flags can ride at once and stay independent.
        let both = Datagram {
            retransmit: true,
            ..probe
        };
        assert_eq!(Datagram::decode(&both.encode()).unwrap(), both);
    }

    #[test]
    fn localhost_path_delivers_every_packet_when_nothing_is_dropped() {
        let report = run_localhost(12, None).expect("udp path");
        assert_eq!(report.sent, 12);
        assert_eq!(report.delivered, 12);
        assert_eq!(report.retransmits, 0);
    }

    #[test]
    fn localhost_path_retransmits_a_dropped_packet_before_its_deadline() {
        let report = run_localhost(8, Some(3)).expect("udp path");
        assert_eq!(report.delivered, 8);
        assert!(report.retransmits >= 1, "{report:?}");
        assert_eq!(report.abandoned, 0);
    }
}
