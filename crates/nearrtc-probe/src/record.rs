//! The record path: the sender's half of `resumption.py::send` for a host app
//! that embeds the transport (`Seal`), and the viewer's half of
//! `resumption.py::consume` (`Decrypt`): open the receiver's record with the
//! session's media key, let a frame through only when it is the expected one
//! or a keyframe, and tell the sender what the viewer now holds.
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::error::Unspecified;
use ring::rand::{SecureRandom, SystemRandom};

pub const KEYFRAME: u8 = 1;
pub const HOLD: u8 = 2;
pub const ECO: u8 = 4;
pub const AUTO: u8 = 8;
pub const QUICK: u8 = 16;
pub const REPLAY: u8 = 32;
pub const DELAYED: u8 = 64;
/// `!IB`: the sender's sequence index and the flags, before the access unit.
const PLAIN_HEADER: usize = 5;
const NONCE: usize = 12;
const TAG: usize = 16;

/// A decrypted access unit on its way to the decoder.
pub struct Frame {
    pub index: u32,
    pub flags: u8,
    pub keyframe: bool,
    pub unit: Vec<u8>,
}

/// The sender's half: the same media key, a fresh nonce per record. `arm`
/// is OR'd into every record's flags (the lab marks its arm there; the
/// viewer reads only `KEYFRAME`).
pub struct Seal {
    key: LessSafeKey,
    random: SystemRandom,
    arm: u8,
}

impl Seal {
    pub fn new(media_key: &[u8; 32], arm: u8) -> Result<Self, Unspecified> {
        Ok(Self {
            key: LessSafeKey::new(UnboundKey::new(&AES_256_GCM, media_key)?),
            random: SystemRandom::new(),
            arm,
        })
    }

    /// Seals `index ‖ flags ‖ unit` as `nonce ‖ ciphertext ‖ tag`, with the
    /// record's wire number as the authenticated data: what the receiver
    /// writes after `num ‖ size`.
    pub fn seal(
        &mut self,
        num: u32,
        index: u32,
        flags: u8,
        unit: &[u8],
    ) -> Result<Vec<u8>, Unspecified> {
        let mut nonce = [0u8; NONCE];
        self.random.fill(&mut nonce)?;
        let mut body = Vec::with_capacity(PLAIN_HEADER + unit.len() + TAG);
        body.extend_from_slice(&index.to_be_bytes());
        body.push(flags | self.arm);
        body.extend_from_slice(unit);
        self.key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&num.to_be_bytes()[..]),
            &mut body,
        )?;
        let mut record = Vec::with_capacity(NONCE + body.len());
        record.extend_from_slice(&nonce);
        record.extend_from_slice(&body);
        Ok(record)
    }
}

pub struct Decrypt {
    key: LessSafeKey,
    /// The record the decoder chain expects next; `None` until a keyframe.
    expected: Option<u32>,
    /// The hold indicated last, so an unchanged value is not repeated;
    /// unset until the first eco frame, as in the supervisor.
    indication: Option<u32>,
    pub gated: u64,
    pub failed: u64,
    /// With it, a record newer than the expected one goes on to the decoder:
    /// the receiver gave up on the one before, and the decoder papers over
    /// the missing picture with the one it has until the keyframe the
    /// receiver asks for arrives. Off, everything waits for that keyframe —
    /// under steady loss that is a freeze every time.
    conceal: bool,
    /// Records let through ahead of a gap.
    pub concealed: u64,
}

impl Decrypt {
    pub fn new(media_key: &[u8; 32]) -> Result<Self, Unspecified> {
        Ok(Self {
            key: LessSafeKey::new(UnboundKey::new(&AES_256_GCM, media_key)?),
            expected: None,
            indication: None,
            gated: 0,
            failed: 0,
            conceal: false,
            concealed: 0,
        })
    }

    pub fn set_conceal(&mut self, on: bool) {
        self.conceal = on;
    }

    /// `record` is what the receiver wrote: `num ‖ size ‖ nonce ‖ ciphertext
    /// ‖ tag`. `Ok(None)` is a frame the gate held back: not the expected
    /// record and no keyframe.
    pub fn open(&mut self, record: &[u8]) -> Result<Option<Frame>, Unspecified> {
        if record.len() < 8 + NONCE + TAG + PLAIN_HEADER {
            return Err(Unspecified);
        }
        let number: [u8; 4] = record[..4].try_into().unwrap();
        let nonce: [u8; NONCE] = record[8..20].try_into().unwrap();
        let mut body = record[20..].to_vec();
        let plain = self.key.open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&number[..]),
            &mut body,
        )?;
        let index = u32::from_be_bytes(plain[..4].try_into().unwrap());
        let flags = plain[4];
        let keyframe = flags & KEYFRAME != 0;
        let number = u32::from_be_bytes(number);
        if self.expected != Some(number) && !keyframe {
            // Ahead of the expected record is a gap; behind it, a late replay.
            let ahead = self
                .expected
                .is_some_and(|expected| number.wrapping_sub(expected) < u32::MAX / 2);
            if !(self.conceal && ahead) {
                self.gated += 1;
                return Ok(None);
            }
            self.concealed += 1;
        }
        self.expected = Some(number.wrapping_add(1));
        Ok(Some(Frame {
            index,
            flags,
            keyframe,
            unit: plain[PLAIN_HEADER..].to_vec(),
        }))
    }

    /// The hold to indicate now that `frame` went to the decoder: `None` when
    /// the frame carries no eco flags or the indication did not change.
    pub fn hold(&mut self, frame: &Frame) -> Option<u32> {
        if frame.flags & ECO == 0 {
            return None;
        }
        let mut held = if frame.flags & HOLD != 0 {
            self.expected.unwrap_or(0)
        } else {
            0
        };
        if frame.flags & AUTO != 0 {
            held |= 1 << 31;
            if frame.flags & QUICK != 0 {
                held |= 1 << 30;
                if frame.flags & REPLAY != 0 {
                    held |= 1 << 29;
                    if frame.flags & DELAYED != 0 {
                        held |= 1 << 28;
                    }
                }
            }
        }
        if Some(held) == self.indication {
            return None;
        }
        self.indication = Some(held);
        Some(held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    /// What the receiver writes for one record: `!II` then nonce and ciphertext.
    fn record(number: u32, body: &[u8]) -> Vec<u8> {
        let mut record = Vec::new();
        record.extend_from_slice(&number.to_be_bytes());
        record.extend_from_slice(&(body.len() as u32).to_be_bytes());
        record.extend_from_slice(body);
        record
    }

    fn key() -> [u8; 32] {
        (0..32).collect::<Vec<u8>>().try_into().unwrap()
    }

    fn keyframe_record() -> Vec<u8> {
        // AESGCM(key).encrypt(nonce, index 7 ‖ flags 0x21 ‖ unit, aad 0), Python `cryptography`.
        // key = bytes(range(32)), nonce = bytes(range(12)).
        record(
            0,
            &hex("000102030405060708090a0b4702d61ce4e5c21b8c241f0fb1e87a6e87d38133f8725577346aeb8a0d7812a11505b8ebb7d8088368b961f2a8a60a1bca7c46aa724a28d14e341343cada15177616d045b3"),
        )
    }

    fn delta_record() -> Vec<u8> {
        // AESGCM(key).encrypt(0x11 × 12, index 8 ‖ flags 0 ‖ "ABC", aad 1).
        record(
            1,
            &hex("111111111111111111111111806094b7b8416ded87fac9b5cb18faaea2d3b62407ff93ad"),
        )
    }

    #[test]
    fn opens_a_python_record() {
        let mut decrypt = Decrypt::new(&key()).unwrap();
        let frame = decrypt.open(&keyframe_record()).unwrap().unwrap();
        assert_eq!(frame.index, 7);
        assert!(frame.keyframe);
        assert_eq!(frame.flags, KEYFRAME | REPLAY);
        // index ‖ flags ‖ a 4-byte AVCC length ‖ the unit
        let mut unit = vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0];
        unit.extend(1..41);
        assert_eq!(frame.unit, unit);
        assert_eq!(decrypt.expected, Some(1));
        let frame = decrypt.open(&delta_record()).unwrap().unwrap();
        assert_eq!(frame.index, 8);
        assert!(!frame.keyframe);
        assert_eq!(frame.unit, b"ABC");
    }

    #[test]
    fn gates_until_a_keyframe() {
        let mut decrypt = Decrypt::new(&key()).unwrap();
        assert!(decrypt.open(&delta_record()).unwrap().is_none());
        assert!(decrypt.open(&delta_record()).unwrap().is_none());
        assert_eq!(decrypt.gated, 2);
        assert!(decrypt.open(&keyframe_record()).unwrap().is_some());
        assert_eq!(decrypt.open(&delta_record()).unwrap().unwrap().unit, b"ABC");
        // The record was already consumed: a repeat is gated again.
        assert!(decrypt.open(&delta_record()).unwrap().is_none());
    }

    #[test]
    fn conceal_lets_a_record_past_a_gap_but_not_a_repeat_or_a_delta_before_the_first_keyframe() {
        let mut decrypt = Decrypt::new(&key()).unwrap();
        decrypt.set_conceal(true);
        // No keyframe yet: still gated.
        assert!(decrypt.open(&sealed(0, 8, 0, b"p")).unwrap().is_none());
        assert_eq!(decrypt.gated, 1);
        assert!(decrypt
            .open(&sealed(0, 7, KEYFRAME, b"idr"))
            .unwrap()
            .is_some());
        // The record after a gap goes through, and the chain now expects the one after it.
        let frame = decrypt.open(&sealed(2, 9, 0, b"q")).unwrap().unwrap();
        assert_eq!(frame.unit, b"q");
        assert_eq!(decrypt.concealed, 1);
        assert_eq!(decrypt.expected, Some(3));
        // A late replay of the missing record is not fed after the decoder moved on.
        assert!(decrypt.open(&sealed(1, 8, 0, b"p")).unwrap().is_none());
        assert_eq!(decrypt.gated, 2);
        // Nor is a repeat of what went through.
        assert!(decrypt.open(&sealed(2, 9, 0, b"q")).unwrap().is_none());
        assert_eq!(decrypt.gated, 3);
        assert_eq!(
            decrypt.open(&sealed(3, 10, 0, b"r")).unwrap().unwrap().unit,
            b"r"
        );
        // Without the switch the gap is gated, and its late replay still plays.
        let mut strict = Decrypt::new(&key()).unwrap();
        strict
            .open(&sealed(0, 7, KEYFRAME, b"idr"))
            .unwrap()
            .unwrap();
        assert!(strict.open(&sealed(2, 9, 0, b"q")).unwrap().is_none());
        assert_eq!(strict.concealed, 0);
        assert_eq!(
            strict.open(&sealed(1, 8, 0, b"p")).unwrap().unwrap().unit,
            b"p"
        );
    }

    /// A record numbered `number` carrying `index ‖ flags ‖ unit`, sealed the
    /// way the supervisor seals it: the number is the aad.
    fn sealed(number: u32, index: u32, flags: u8, unit: &[u8]) -> Vec<u8> {
        let mut plain = index.to_be_bytes().to_vec();
        plain.push(flags);
        plain.extend_from_slice(unit);
        let nonce = [(number as u8).wrapping_add(1); 12];
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key()).unwrap())
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(&number.to_be_bytes()[..]),
                &mut plain,
            )
            .unwrap();
        let mut body = nonce.to_vec();
        body.extend(plain);
        record(number, &body)
    }

    #[test]
    fn rejects_tampering_and_truncation() {
        let mut decrypt = Decrypt::new(&key()).unwrap();
        let mut record = keyframe_record();
        record[30] ^= 1;
        assert!(decrypt.open(&record).is_err());
        assert!(decrypt.open(&keyframe_record()[..40]).is_err());
    }

    #[test]
    fn hold_mirrors_the_supervisor() {
        let mut decrypt = Decrypt::new(&key()).unwrap();
        decrypt.open(&keyframe_record()).unwrap().unwrap();
        let frame = |flags: u8| Frame {
            index: 0,
            flags,
            keyframe: false,
            unit: Vec::new(),
        };
        assert_eq!(decrypt.hold(&frame(KEYFRAME)), None);
        assert_eq!(decrypt.hold(&frame(ECO)), Some(0));
        assert_eq!(decrypt.hold(&frame(ECO)), None);
        assert_eq!(decrypt.hold(&frame(ECO | HOLD)), Some(1));
        assert_eq!(
            decrypt.hold(&frame(ECO | AUTO | QUICK | REPLAY | DELAYED)),
            Some(1 << 31 | 1 << 30 | 1 << 29 | 1 << 28)
        );
        assert_eq!(
            decrypt.hold(&frame(ECO | HOLD | AUTO | QUICK)),
            Some(1 << 31 | 1 << 30 | 1)
        );
    }

    #[test]
    fn a_sealed_record_opens_with_the_same_key_and_its_wire_number() {
        let mut seal = Seal::new(&key(), REPLAY).unwrap();
        let mut decrypt = Decrypt::new(&key()).unwrap();
        let record = seal.seal(7, 7, KEYFRAME, &[9u8; 300]).unwrap();
        assert_eq!(record.len(), 12 + 5 + 300 + 16);
        // What the receiver writes: `num ‖ size ‖ record`.
        let mut wire = 7u32.to_be_bytes().to_vec();
        wire.extend_from_slice(&(record.len() as u32).to_be_bytes());
        wire.extend_from_slice(&record);
        let frame = decrypt.open(&wire).unwrap().unwrap();
        assert!(frame.keyframe);
        assert_eq!((frame.index, frame.unit.len()), (7, 300));
        assert_eq!(frame.flags, KEYFRAME | REPLAY);
        // The same record under another wire number does not open.
        let mut other = wire.clone();
        other[..4].copy_from_slice(&8u32.to_be_bytes());
        assert!(decrypt.open(&other).is_err());
    }
}
