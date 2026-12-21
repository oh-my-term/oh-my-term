//! Transport encryption: `[proto_ver u16][seq u64][ct_len u32][ciphertext]`
//!
//! The 14-byte header is readable before decryption and is used as the AEAD
//! AAD, so `frame_type` can stay inside the ciphertext (design §5.2). Each
//! direction has its own key and `seq` space; the sequence is strictly
//! monotonic and a mismatch aborts the connection.

use crate::wire::ControlFrame;
use crate::{PeerError, Result, MAX_CIPHERTEXT_LEN, MAX_CONN_SEQ, MAX_PLAINTEXT_LEN};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};

pub const DIR_I2R: u32 = 0x0000_0001;
pub const DIR_R2I: u32 = 0x0000_0002;
pub const TAG_LEN: usize = 16;
pub const HEADER_LEN: usize = 14;

pub struct SessionCrypto {
    send: SessionSender,
    recv: SessionReceiver,
}

/// Write-side half of a session. Owned by the connection writer thread so
/// reads never contend with writes.
pub struct SessionSender {
    cipher: ChaCha20Poly1305,
    dir: u32,
    seq: u64,
    max_seq: u64,
}

/// Read-side half of a session. Owned by the connection reader thread.
pub struct SessionReceiver {
    cipher: ChaCha20Poly1305,
    dir: u32,
    seq: u64,
    max_seq: u64,
}

impl SessionCrypto {
    /// `initiator` selects which derived key is used for sending. Keys are
    /// 32-byte HKDF outputs; the direction tag is part of the nonce, not the
    /// key, so both sides derive the same two keys but use them in opposite
    /// directions.
    pub fn new(k_i2r: &[u8; 32], k_r2i: &[u8; 32], initiator: bool) -> Self {
        let (send_key, recv_key, send_dir, recv_dir) = if initiator {
            (k_i2r, k_r2i, DIR_I2R, DIR_R2I)
        } else {
            (k_r2i, k_i2r, DIR_R2I, DIR_I2R)
        };
        Self {
            send: SessionSender {
                cipher: ChaCha20Poly1305::new(send_key.into()),
                dir: send_dir,
                seq: 0,
                max_seq: MAX_CONN_SEQ,
            },
            recv: SessionReceiver {
                cipher: ChaCha20Poly1305::new(recv_key.into()),
                dir: recv_dir,
                seq: 0,
                max_seq: MAX_CONN_SEQ,
            },
        }
    }

    /// Split into write/read halves after the handshake, so the reader and
    /// writer threads never share a mutex.
    pub fn split(self) -> (SessionSender, SessionReceiver) {
        (self.send, self.recv)
    }

    /// Test hook: shrink the per-direction sequence budget so the
    /// boundary/close behaviour can be exercised without 4 GiB of frames.
    pub fn set_max_seq(&mut self, max_seq: u64) {
        self.send.max_seq = max_seq.max(1);
        self.recv.max_seq = max_seq.max(1);
    }

    pub fn seal(&mut self, frame: &ControlFrame) -> Result<Vec<u8>> {
        self.send.seal(frame)
    }

    pub fn open(&mut self, wire: &[u8]) -> Result<ControlFrame> {
        self.recv.open(wire)
    }

    pub fn send_seq(&self) -> u64 {
        self.send.seq
    }

    pub fn recv_seq(&self) -> u64 {
        self.recv.seq
    }
}

impl SessionSender {
    pub fn seal(&mut self, frame: &ControlFrame) -> Result<Vec<u8>> {
        let plaintext = frame.encode()?;
        if plaintext.len() > MAX_PLAINTEXT_LEN {
            return Err(PeerError::Protocol("plaintext exceeds the frame cap"));
        }
        if self.seq >= self.max_seq {
            return Err(PeerError::Protocol("send sequence exhausted; rekey required"));
        }
        let ct_len = plaintext.len() + TAG_LEN;
        let mut out = Vec::with_capacity(HEADER_LEN + ct_len);
        out.extend_from_slice(&crate::PROTOCOL.to_be_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&(ct_len as u32).to_be_bytes());
        let aad = out.clone();
        let nonce = nonce_for(self.dir, self.seq);
        let ciphertext = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| PeerError::Auth("transport encryption failed"))?;
        out.extend_from_slice(&ciphertext);
        self.seq += 1;
        Ok(out)
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn remaining_frames(&self) -> u64 {
        self.max_seq.saturating_sub(self.seq)
    }

    pub fn max_seq(&self) -> u64 {
        self.max_seq
    }
}

impl SessionReceiver {
    pub fn open(&mut self, wire: &[u8]) -> Result<ControlFrame> {
        if wire.len() < HEADER_LEN + TAG_LEN {
            return Err(PeerError::Protocol("transport frame is truncated"));
        }
        let version = u16::from_be_bytes([wire[0], wire[1]]);
        if version != crate::PROTOCOL {
            return Err(PeerError::VersionIncompatible {
                peer: version,
                local: crate::PROTOCOL,
            });
        }
        let seq = u64::from_be_bytes(wire[2..10].try_into().unwrap());
        let ct_len = u32::from_be_bytes(wire[10..14].try_into().unwrap()) as usize;
        if !(TAG_LEN + 2..=MAX_CIPHERTEXT_LEN).contains(&ct_len) {
            return Err(PeerError::Protocol("ciphertext length out of range"));
        }
        if wire.len() != HEADER_LEN + ct_len {
            return Err(PeerError::Protocol("transport frame length mismatch"));
        }
        if seq >= self.max_seq {
            return Err(PeerError::Protocol("peer sequence exceeds the connection budget"));
        }
        if seq != self.seq {
            return Err(PeerError::Protocol("transport sequence mismatch"));
        }
        let aad = &wire[..HEADER_LEN];
        let nonce = nonce_for(self.dir, seq);
        let plaintext = self
            .cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &wire[HEADER_LEN..],
                    aad,
                },
            )
            .map_err(|_| PeerError::Auth("transport frame authentication failed"))?;
        if plaintext.len() > MAX_PLAINTEXT_LEN {
            return Err(PeerError::Protocol("plaintext exceeds the frame cap"));
        }
        self.seq += 1;
        ControlFrame::decode(&plaintext)
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }
}

fn nonce_for(dir: u32, seq: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[..4].copy_from_slice(&dir.to_be_bytes());
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    nonce
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::hkdf_sha256;

    fn pair() -> (SessionCrypto, SessionCrypto) {
        let k_i2r: [u8; 32] = hkdf_sha256(b"ikm", b"salt", &[b"i2r"], 32)
            .try_into()
            .unwrap();
        let k_r2i: [u8; 32] = hkdf_sha256(b"ikm", b"salt", &[b"r2i"], 32)
            .try_into()
            .unwrap();
        (
            SessionCrypto::new(&k_i2r, &k_r2i, true),
            SessionCrypto::new(&k_i2r, &k_r2i, false),
        )
    }

    #[test]
    fn both_directions_roundtrip_and_sequences_advance() {
        let (mut initiator, mut responder) = pair();
        let wire = initiator
            .seal(&ControlFrame::Text {
                msg_id: [1u8; 16],
                sent_at_ms: 1,
                text: "hello".into(),
            })
            .unwrap();
        assert_eq!(initiator.send_seq(), 1);
        let frame = responder.open(&wire).unwrap();
        assert_eq!(responder.recv_seq(), 1);
        assert!(matches!(frame, ControlFrame::Text { .. }));

        let wire = responder.seal(&ControlFrame::Pong(7)).unwrap();
        assert_eq!(responder.send_seq(), 1);
        assert!(matches!(initiator.open(&wire).unwrap(), ControlFrame::Pong(7)));
    }

    #[test]
    fn replayed_reordered_and_tampered_frames_are_rejected() {
        let (mut initiator, mut responder) = pair();
        let first = initiator.seal(&ControlFrame::Ping(1)).unwrap();
        let second = initiator.seal(&ControlFrame::Ping(2)).unwrap();
        // Reordered delivery fails the strict sequence check.
        assert!(responder.open(&second).is_err());
        assert!(responder.open(&first).unwrap() == ControlFrame::Ping(1));
        // Replay of the consumed frame fails.
        assert!(responder.open(&first).is_err());

        let mut tampered = initiator.seal(&ControlFrame::Ping(3)).unwrap();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        // The header seq still matches, so this reaches the AEAD and fails.
        assert!(responder.open(&tampered).is_err());

        // Header tampering (seq) is caught before decryption.
        let mut header_tampered = initiator.seal(&ControlFrame::Ping(4)).unwrap();
        header_tampered[9] ^= 0x01;
        assert!(responder.open(&header_tampered).is_err());
    }

    #[test]
    fn wrong_direction_or_wrong_key_fails() {
        let (mut initiator, _) = pair();
        let (mut other_i, _) = pair();
        let wire = initiator.seal(&ControlFrame::Ping(1)).unwrap();
        let mut third = SessionCrypto::new(&[9u8; 32], &[9u8; 32], false);
        assert!(third.open(&wire).is_err());
        let cross = other_i.seal(&ControlFrame::Ping(1)).unwrap();
        assert!(third.open(&cross).is_err());
    }
}
