//! Canonical wire encoding for the peer protocol.
//!
//! Handshake messages (design §3.4) and encrypted transport frames
//! (design §5.2) are encoded here. Hand-rolled big-endian encoding keeps the
//! fixed vectors stable and avoids pulling the terminal `omt_v3` protobuf into
//! a feature that must work without omtc.

pub const MAGIC: [u8; 4] = *b"OMTP";
pub const HELLO_LEN: usize = 123;
pub const HELLO_REPLY_PREFIX_LEN: usize = 103;
pub const MAX_HANDSHAKE_CT_LEN: usize = 16 * 1024;
pub const FRAME_HEADER_LEN: usize = 14;
pub const MAX_SEALED_CT_LEN: usize = 512 * 1024 + 16;
pub const TEXT_MAX_BYTES: usize = 256 * 1024;
pub const FILENAME_MAX_BYTES: usize = 255;

/// `FileAccept.reject_reason` values (0 is only used when accepted).
pub const REJECT_USER_REJECTED: u8 = 1;
pub const REJECT_BUSY: u8 = 2;
pub const REJECT_DISK_FULL: u8 = 3;
pub const REJECT_INVALID_OFFER: u8 = 4;
pub const REJECT_SEQ_BUDGET: u8 = 5;
pub const MAX_REJECT_REASON: u8 = REJECT_SEQ_BUDGET;
/// Decoded error/text strings carried in FILE_* frames.
pub const PAYLOAD_TEXT_MAX_BYTES: usize = 1024;
/// CERT_REFRESH minimum per the frozen frame table (spec §3.4.2).
pub const CERT_REFRESH_MIN_BYTES: usize = 84;

pub const MSG_HELLO: u8 = 0x01;
pub const MSG_HELLO_REPLY: u8 = 0x02;
pub const MSG_AUTH_FINISH: u8 = 0x03;

pub const FRAME_PAIR_STATUS: u8 = 0x01;
pub const FRAME_PING: u8 = 0x02;
pub const FRAME_PONG: u8 = 0x03;
pub const FRAME_CERT_REFRESH: u8 = 0x04;
pub const FRAME_CLOSE: u8 = 0x05;
pub const FRAME_TEXT_MSG: u8 = 0x10;
pub const FRAME_TEXT_ACK: u8 = 0x11;
pub const FRAME_FILE_OFFER: u8 = 0x20;
pub const FRAME_FILE_ACCEPT: u8 = 0x21;
pub const FRAME_FILE_CHUNK: u8 = 0x22;
pub const FRAME_FILE_WINDOW: u8 = 0x23;
pub const FRAME_FILE_FINISH: u8 = 0x24;
pub const FRAME_FILE_COMPLETE: u8 = 0x25;
pub const FRAME_FILE_CANCEL: u8 = 0x26;

use crate::{PeerError, Result};

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_str16(out: &mut Vec<u8>, value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let len = u16::try_from(bytes.len()).map_err(|_| PeerError::Protocol("string too long"))?;
    put_u16(out, len);
    out.extend_from_slice(bytes);
    Ok(())
}
fn put_bytes32(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(value);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerHello {
    pub eph_pub: [u8; 32],
    pub nonce: [u8; 32],
    pub commit: [u8; 32],
    pub acct_proof: [u8; 16],
}

impl PeerHello {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HELLO_LEN);
        out.extend_from_slice(&MAGIC);
        put_u16(&mut out, crate::PROTOCOL);
        out.push(MSG_HELLO);
        put_u32(&mut out, 0);
        put_bytes32(&mut out, &self.eph_pub);
        put_bytes32(&mut out, &self.nonce);
        put_bytes32(&mut out, &self.commit);
        put_bytes32(&mut out, &self.acct_proof);
        debug_assert_eq!(out.len(), HELLO_LEN);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != HELLO_LEN {
            return Err(PeerError::Protocol("hello length mismatch"));
        }
        if bytes[..4] != MAGIC {
            return Err(PeerError::Protocol("hello magic mismatch"));
        }
        let version = u16::from_be_bytes([bytes[4], bytes[5]]);
        if version != crate::PROTOCOL {
            return Err(PeerError::VersionIncompatible {
                peer: version,
                local: crate::PROTOCOL,
            });
        }
        if bytes[6] != MSG_HELLO {
            return Err(PeerError::Protocol("hello message type mismatch"));
        }
        if u32::from_be_bytes([bytes[7], bytes[8], bytes[9], bytes[10]]) != 0 {
            return Err(PeerError::Protocol("hello reserved flags must be zero"));
        }
        let mut cursor = 11;
        let eph_pub: [u8; 32] = bytes[cursor..cursor + 32].try_into().unwrap();
        cursor += 32;
        let nonce: [u8; 32] = bytes[cursor..cursor + 32].try_into().unwrap();
        cursor += 32;
        let commit: [u8; 32] = bytes[cursor..cursor + 32].try_into().unwrap();
        cursor += 32;
        let acct_proof: [u8; 16] = bytes[cursor..cursor + 16].try_into().unwrap();
        Ok(Self {
            eph_pub,
            nonce,
            commit,
            acct_proof,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloReplyPrefix {
    pub eph_pub: [u8; 32],
    pub nonce: [u8; 32],
    pub r_r: [u8; 32],
}

impl HelloReplyPrefix {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HELLO_REPLY_PREFIX_LEN);
        put_u16(&mut out, crate::PROTOCOL);
        out.push(MSG_HELLO_REPLY);
        put_u32(&mut out, 0);
        put_bytes32(&mut out, &self.eph_pub);
        put_bytes32(&mut out, &self.nonce);
        put_bytes32(&mut out, &self.r_r);
        debug_assert_eq!(out.len(), HELLO_REPLY_PREFIX_LEN);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != HELLO_REPLY_PREFIX_LEN {
            return Err(PeerError::Protocol("hello reply prefix length mismatch"));
        }
        let version = u16::from_be_bytes([bytes[0], bytes[1]]);
        if version != crate::PROTOCOL {
            return Err(PeerError::VersionIncompatible {
                peer: version,
                local: crate::PROTOCOL,
            });
        }
        if bytes[2] != MSG_HELLO_REPLY {
            return Err(PeerError::Protocol("hello reply message type mismatch"));
        }
        if u32::from_be_bytes([bytes[3], bytes[4], bytes[5], bytes[6]]) != 0 {
            return Err(PeerError::Protocol("hello reply reserved flags must be zero"));
        }
        let eph_pub: [u8; 32] = bytes[7..39].try_into().unwrap();
        let nonce: [u8; 32] = bytes[39..71].try_into().unwrap();
        let r_r: [u8; 32] = bytes[71..103].try_into().unwrap();
        Ok(Self {
            eph_pub,
            nonce,
            r_r,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PairStatus {
    Paired = 0,
    Unpaired = 1,
    Accepted = 2,
    Rejected = 3,
}

impl PairStatus {
    pub fn decode(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Paired),
            1 => Ok(Self::Unpaired),
            2 => Ok(Self::Accepted),
            3 => Ok(Self::Rejected),
            _ => Err(PeerError::Protocol("unknown pair status")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CloseReason {
    UserClose = 0,
    RekeyRequired = 1,
    AuthExpired = 2,
    ProtocolViolation = 3,
}

impl CloseReason {
    pub fn decode(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::UserClose),
            1 => Ok(Self::RekeyRequired),
            2 => Ok(Self::AuthExpired),
            3 => Ok(Self::ProtocolViolation),
            _ => Err(PeerError::Protocol("unknown close reason")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CancelReason {
    UserCancel = 0,
    Rejected = 1,
    ProtocolViolation = 2,
    DiskFull = 3,
    UnsupportedResume = 4,
    NoProgress = 5,
    LocalError = 6,
}

impl CancelReason {
    pub fn decode(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::UserCancel),
            1 => Ok(Self::Rejected),
            2 => Ok(Self::ProtocolViolation),
            3 => Ok(Self::DiskFull),
            4 => Ok(Self::UnsupportedResume),
            5 => Ok(Self::NoProgress),
            6 => Ok(Self::LocalError),
            _ => Err(PeerError::Protocol("unknown cancel reason")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOffer {
    pub transfer_id: [u8; 16],
    pub total_bytes: u64,
    pub chunk_size: u32,
    pub filename: String,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAccept {
    pub transfer_id: [u8; 16],
    pub accepted: bool,
    pub reject_reason: u8,
    pub initial_granted_limit: u64,
    pub resume_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChunk {
    pub transfer_id: [u8; 16],
    pub offset: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileWindow {
    pub transfer_id: [u8; 16],
    pub acked_offset: u64,
    pub granted_limit: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFinish {
    pub transfer_id: [u8; 16],
    pub sha256: [u8; 32],
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileComplete {
    pub transfer_id: [u8; 16],
    pub ok: bool,
    pub error: String,
}

/// Decoded control frame. `frame_type` lives inside the ciphertext; the
/// cleartext frame header is only `[proto_ver][seq][ct_len]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlFrame {
    PairStatus(PairStatus),
    Ping(u64),
    Pong(u64),
    CertRefresh(Vec<u8>),
    Close(CloseReason),
    Text {
        msg_id: [u8; 16],
        sent_at_ms: i64,
        text: String,
    },
    TextAck([u8; 16]),
    FileOffer(FileOffer),
    FileAccept(FileAccept),
    FileChunk(FileChunk),
    FileWindow(FileWindow),
    FileFinish(FileFinish),
    FileComplete(FileComplete),
    FileCancel {
        transfer_id: [u8; 16],
        reason: CancelReason,
        text: String,
    },
}

impl ControlFrame {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            ControlFrame::PairStatus(status) => {
                out.push(FRAME_PAIR_STATUS);
                out.push(*status as u8);
            }
            ControlFrame::Ping(ts) => {
                out.push(FRAME_PING);
                put_u64(&mut out, *ts);
            }
            ControlFrame::Pong(ts) => {
                out.push(FRAME_PONG);
                put_u64(&mut out, *ts);
            }
            ControlFrame::CertRefresh(cert) => {
                out.push(FRAME_CERT_REFRESH);
                put_u32(&mut out, u32::try_from(cert.len()).map_err(|_| PeerError::Protocol("certificate too long"))?);
                out.extend_from_slice(cert);
            }
            ControlFrame::Close(reason) => {
                out.push(FRAME_CLOSE);
                out.push(*reason as u8);
            }
            ControlFrame::Text {
                msg_id,
                sent_at_ms,
                text,
            } => {
                out.push(FRAME_TEXT_MSG);
                out.extend_from_slice(msg_id);
                put_i64(&mut out, *sent_at_ms);
                put_u32(
                    &mut out,
                    u32::try_from(text.len()).map_err(|_| PeerError::Protocol("text too long"))?,
                );
                out.extend_from_slice(text.as_bytes());
            }
            ControlFrame::TextAck(msg_id) => {
                out.push(FRAME_TEXT_ACK);
                out.extend_from_slice(msg_id);
            }
            ControlFrame::FileOffer(offer) => {
                out.push(FRAME_FILE_OFFER);
                out.extend_from_slice(&offer.transfer_id);
                put_u64(&mut out, offer.total_bytes);
                put_u32(&mut out, offer.chunk_size);
                put_str16(&mut out, &offer.filename)?;
                put_str16(&mut out, &offer.mime)?;
            }
            ControlFrame::FileAccept(accept) => {
                out.push(FRAME_FILE_ACCEPT);
                out.extend_from_slice(&accept.transfer_id);
                out.push(u8::from(accept.accepted));
                out.push(accept.reject_reason);
                put_u64(&mut out, accept.initial_granted_limit);
                put_u64(&mut out, accept.resume_offset);
            }
            ControlFrame::FileChunk(chunk) => {
                if chunk.data.is_empty() {
                    return Err(PeerError::Protocol("empty file chunk"));
                }
                out.push(FRAME_FILE_CHUNK);
                out.extend_from_slice(&chunk.transfer_id);
                put_u64(&mut out, chunk.offset);
                out.extend_from_slice(&chunk.data);
            }
            ControlFrame::FileWindow(window) => {
                out.push(FRAME_FILE_WINDOW);
                out.extend_from_slice(&window.transfer_id);
                put_u64(&mut out, window.acked_offset);
                put_u64(&mut out, window.granted_limit);
            }
            ControlFrame::FileFinish(finish) => {
                out.push(FRAME_FILE_FINISH);
                out.extend_from_slice(&finish.transfer_id);
                out.extend_from_slice(&finish.sha256);
                put_u64(&mut out, finish.total_bytes);
            }
            ControlFrame::FileComplete(complete) => {
                out.push(FRAME_FILE_COMPLETE);
                out.extend_from_slice(&complete.transfer_id);
                out.push(u8::from(complete.ok));
                put_str16(&mut out, &complete.error)?;
            }
            ControlFrame::FileCancel {
                transfer_id,
                reason,
                text,
            } => {
                out.push(FRAME_FILE_CANCEL);
                out.extend_from_slice(transfer_id);
                out.push(*reason as u8);
                put_str16(&mut out, text)?;
            }
        }
        if out.len() > crate::MAX_PLAINTEXT_LEN {
            return Err(PeerError::Protocol("control frame exceeds the plaintext cap"));
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(PeerError::Protocol("empty control frame"));
        }
        let kind = bytes[0];
        let mut cursor = Cursor::new(&bytes[1..]);
        let frame = match kind {
            FRAME_PAIR_STATUS => ControlFrame::PairStatus(PairStatus::decode(cursor.u8()?)?),
            FRAME_PING => ControlFrame::Ping(cursor.u64()?),
            FRAME_PONG => ControlFrame::Pong(cursor.u64()?),
            FRAME_CERT_REFRESH => {
                let len = cursor.u32()? as usize;
                if !(CERT_REFRESH_MIN_BYTES..=MAX_HANDSHAKE_CT_LEN).contains(&len) {
                    return Err(PeerError::Protocol("certificate refresh length out of range"));
                }
                ControlFrame::CertRefresh(cursor.bytes(len)?.to_vec())
            }
            FRAME_CLOSE => ControlFrame::Close(CloseReason::decode(cursor.u8()?)?),
            FRAME_TEXT_MSG => {
                let msg_id = cursor.array16()?;
                let sent_at_ms = cursor.i64()?;
                let len = cursor.u32()? as usize;
                if len > TEXT_MAX_BYTES {
                    return Err(PeerError::Protocol("text exceeds the per-message cap"));
                }
                let text = std::str::from_utf8(cursor.bytes(len)?)
                    .map_err(|_| PeerError::Protocol("text is not UTF-8"))?
                    .to_string();
                ControlFrame::Text {
                    msg_id,
                    sent_at_ms,
                    text,
                }
            }
            FRAME_TEXT_ACK => ControlFrame::TextAck(cursor.array16()?),
            FRAME_FILE_OFFER => {
                let transfer_id = cursor.array16()?;
                let total_bytes = cursor.u64()?;
                let chunk_size = cursor.u32()?;
                if !(16 * 1024..=256 * 1024).contains(&chunk_size) {
                    return Err(PeerError::Protocol("chunk size out of range"));
                }
                let filename = cursor.string16()?;
                if filename.is_empty() || filename.len() > FILENAME_MAX_BYTES {
                    return Err(PeerError::Protocol("filename length out of range"));
                }
                let mime = cursor.string16()?;
                if mime.len() > 255 {
                    return Err(PeerError::Protocol("mime length out of range"));
                }
                ControlFrame::FileOffer(FileOffer {
                    transfer_id,
                    total_bytes,
                    chunk_size,
                    filename,
                    mime,
                })
            }
            FRAME_FILE_ACCEPT => {
                let transfer_id = cursor.array16()?;
                let accepted = decode_bool(cursor.u8()?)?;
                let reject_reason = cursor.u8()?;
                if reject_reason > MAX_REJECT_REASON {
                    return Err(PeerError::Protocol("unknown reject reason"));
                }
                let initial_granted_limit = cursor.u64()?;
                let resume_offset = cursor.u64()?;
                ControlFrame::FileAccept(FileAccept {
                    transfer_id,
                    accepted,
                    reject_reason,
                    initial_granted_limit,
                    resume_offset,
                })
            }
            FRAME_FILE_CHUNK => {
                let transfer_id = cursor.array16()?;
                let offset = cursor.u64()?;
                let data = cursor.rest().to_vec();
                if data.is_empty() {
                    return Err(PeerError::Protocol("empty file chunk"));
                }
                if data.len() > crate::MAX_PLAINTEXT_LEN {
                    return Err(PeerError::Protocol("chunk exceeds the plaintext cap"));
                }
                ControlFrame::FileChunk(FileChunk {
                    transfer_id,
                    offset,
                    data,
                })
            }
            FRAME_FILE_WINDOW => {
                let transfer_id = cursor.array16()?;
                let acked_offset = cursor.u64()?;
                let granted_limit = cursor.u64()?;
                ControlFrame::FileWindow(FileWindow {
                    transfer_id,
                    acked_offset,
                    granted_limit,
                })
            }
            FRAME_FILE_FINISH => {
                let transfer_id = cursor.array16()?;
                let sha256 = cursor.array32()?;
                let total_bytes = cursor.u64()?;
                ControlFrame::FileFinish(FileFinish {
                    transfer_id,
                    sha256,
                    total_bytes,
                })
            }
            FRAME_FILE_COMPLETE => {
                let transfer_id = cursor.array16()?;
                let ok = decode_bool(cursor.u8()?)?;
                let error = cursor.string16()?;
                if error.len() > PAYLOAD_TEXT_MAX_BYTES {
                    return Err(PeerError::Protocol("completion text is too long"));
                }
                ControlFrame::FileComplete(FileComplete {
                    transfer_id,
                    ok,
                    error,
                })
            }
            FRAME_FILE_CANCEL => {
                let transfer_id = cursor.array16()?;
                let reason = CancelReason::decode(cursor.u8()?)?;
                let text = cursor.string16()?;
                if text.len() > PAYLOAD_TEXT_MAX_BYTES {
                    return Err(PeerError::Protocol("cancel text is too long"));
                }
                ControlFrame::FileCancel {
                    transfer_id,
                    reason,
                    text,
                }
            }
            _ => return Err(PeerError::Protocol("unknown control frame type")),
        };
        if !cursor.is_empty() {
            return Err(PeerError::Protocol("trailing bytes in control frame"));
        }
        Ok(frame)
    }
}

fn decode_bool(value: u8) -> Result<bool> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(PeerError::Protocol("boolean field must be 0x00 or 0x01")),
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn is_empty(&self) -> bool {
        self.pos == self.data.len()
    }
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(PeerError::Protocol("length overflow"))?;
        if end > self.data.len() {
            return Err(PeerError::Protocol("truncated frame"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn array16(&mut self) -> Result<[u8; 16]> {
        Ok(self.take(16)?.try_into().unwrap())
    }
    fn array32(&mut self) -> Result<[u8; 32]> {
        Ok(self.take(32)?.try_into().unwrap())
    }
    fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        self.take(len)
    }
    fn string16(&mut self) -> Result<String> {
        let len = u16::from_be_bytes(self.take(2)?.try_into().unwrap()) as usize;
        Ok(std::str::from_utf8(self.take(len)?)
            .map_err(|_| PeerError::Protocol("string is not UTF-8"))?
            .to_string())
    }
    fn rest(&mut self) -> &'a [u8] {
        let slice = &self.data[self.pos..];
        self.pos = self.data.len();
        slice
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_has_the_fixed_length_and_rejects_bad_flags() {
        let hello = PeerHello {
            eph_pub: [1u8; 32],
            nonce: [2u8; 32],
            commit: [3u8; 32],
            acct_proof: [4u8; 16],
        };
        let bytes = hello.encode();
        assert_eq!(bytes.len(), HELLO_LEN);
        assert_eq!(PeerHello::decode(&bytes).unwrap(), hello);
        let mut tampered = bytes.clone();
        tampered[10] = 1;
        assert!(PeerHello::decode(&tampered).is_err());
        let mut version = bytes;
        version[5] = 2;
        assert!(matches!(
            PeerHello::decode(&version),
            Err(PeerError::VersionIncompatible { .. })
        ));
    }

    #[test]
    fn hello_reply_prefix_has_the_fixed_length() {
        let prefix = HelloReplyPrefix {
            eph_pub: [5u8; 32],
            nonce: [6u8; 32],
            r_r: [7u8; 32],
        };
        let bytes = prefix.encode();
        assert_eq!(bytes.len(), HELLO_REPLY_PREFIX_LEN);
        assert_eq!(HelloReplyPrefix::decode(&bytes).unwrap(), prefix);
    }

    #[test]
    fn control_frames_roundtrip() {
        let transfer_id = [9u8; 16];
        let frames = vec![
            ControlFrame::PairStatus(PairStatus::Unpaired),
            ControlFrame::Ping(42),
            ControlFrame::Text {
                msg_id: [1u8; 16],
                sent_at_ms: 1_700_000_000_000,
                text: "你好 <b>x</b>".to_string(),
            },
            ControlFrame::FileOffer(FileOffer {
                transfer_id,
                total_bytes: 4 * 1024 * 1024,
                chunk_size: 256 * 1024,
                filename: "report.pdf".to_string(),
                mime: "application/pdf".to_string(),
            }),
            ControlFrame::FileChunk(FileChunk {
                transfer_id,
                offset: 1024,
                data: vec![7u8; 1024],
            }),
            ControlFrame::FileFinish(FileFinish {
                transfer_id,
                sha256: [8u8; 32],
                total_bytes: 4096,
            }),
        ];
        for frame in frames {
            let bytes = frame.encode().unwrap();
            assert_eq!(ControlFrame::decode(&bytes).unwrap(), frame);
        }
    }

    #[test]
    fn control_frame_rejects_trailing_and_truncated_bytes() {
        let bytes = ControlFrame::Ping(1).encode().unwrap();
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(ControlFrame::decode(&trailing).is_err());
        assert!(ControlFrame::decode(&bytes[..bytes.len() - 1]).is_err());
    }
}
