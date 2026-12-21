//! Fragmentation / reassembly over the DataChannel (#208 design record §5.7).
//!
//! str0m caps one SCTP user message at 64 KiB (spike-verified), while omt
//! frames run to 2 MiB (file chunks 256–512 KiB), so every omt frame is cut
//! into ≤16 KiB chunks and reassembled on the far side.
//!
//! Channel is ordered + reliable, so chunk order is guaranteed and
//! reassembly is a single append slot. An incomplete frame that stalls past
//! `FRAGMENT_TIMEOUT` is a **path failure** (surfaced as `Failed` so the
//! caller falls back to the WS relay and the unacked-buffer layer redelivers)
//! — never a discard: discarding would manufacture a permanent seq gap in
//! the E2E stream.

pub const CHUNK_SIZE: usize = 16 * 1024;
/// 1 version byte + 4 frame id + 2 chunk index + 2 chunk total.
const HEADER: usize = 9;
pub const MAX_FRAME: usize = 2 * 1024 * 1024;
pub const FRAGMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Optional in-band UDP DataChannel control/health tags (emitted ONLY when the
/// peer advertised `tcp_proto == Some(DIRECT_TCP_PROTO_V1)`, so legacy peers
/// never see non-`0x01` chunks). Wire shape: `[tag u8][payload u64 BE]` (9 B).
pub const PROBE_PING_TAG: u8 = 0x02;
pub const PROBE_PONG_TAG: u8 = 0x03;
/// Sent by `Controlling` over the ordered UDP DataChannel once it has
/// exclusively committed to UDP (aborting Direct-TCP), so `Answering` never
/// commits to a different transport than `Controlling`.
pub const COMMIT_UDP_TAG: u8 = 0x04;

pub fn encode_probe(is_pong: bool, token: u64) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[0] = if is_pong { PROBE_PONG_TAG } else { PROBE_PING_TAG };
    out[1..9].copy_from_slice(&token.to_be_bytes());
    out
}

/// Decode an in-band UDP health probe. Returns `Some((is_pong, token))` when
/// `data` is a well-formed 9-byte Ping/Pong, `None` for other chunks.
pub fn decode_probe(data: &[u8]) -> Option<(bool, u64)> {
    if data.len() != 9 {
        return None;
    }
    let is_pong = match data[0] {
        PROBE_PING_TAG => false,
        PROBE_PONG_TAG => true,
        _ => return None,
    };
    let token = u64::from_be_bytes(data[1..9].try_into().ok()?);
    Some((is_pong, token))
}

pub fn encode_commit_udp() -> [u8; 9] {
    let mut out = [0u8; 9];
    out[0] = COMMIT_UDP_TAG;
    out
}

pub fn is_commit_udp(data: &[u8]) -> bool {
    data.len() == 9 && data[0] == COMMIT_UDP_TAG
}

#[derive(Debug, thiserror::Error)]
pub enum FragError {
    #[error("frame exceeds max size ({0} > {1})")]
    TooLarge(usize, usize),
    #[error("protocol violation: {0}")]
    Protocol(String),
    #[error("fragment timeout: frame {0} stalled {1:?}")]
    Timeout(u32, std::time::Duration),
}

/// Split `frame` into wire chunks: `[0x01][frame_id u32 BE][idx u16 BE]
/// [total u16 BE][payload]`. `frame_id` is the caller's monotonic counter —
/// fragments of different frames never interleave (one in-flight fragmented
/// frame per channel, design §5.7).
pub fn fragment(frame: &[u8], frame_id: u32) -> Result<Vec<Vec<u8>>, FragError> {
    if frame.is_empty() {
        return Err(FragError::Protocol("empty frame".into()));
    }
    if frame.len() > MAX_FRAME {
        return Err(FragError::TooLarge(frame.len(), MAX_FRAME));
    }
    let payload_cap = CHUNK_SIZE - HEADER;
    let total = frame.len().div_ceil(payload_cap);
    debug_assert!(total <= u16::MAX as usize);
    let mut out = Vec::with_capacity(total);
    for (idx, part) in frame.chunks(payload_cap).enumerate() {
        let mut chunk = Vec::with_capacity(HEADER + part.len());
        chunk.push(0x01);
        chunk.extend_from_slice(&frame_id.to_be_bytes());
        chunk.extend_from_slice(&(idx as u16).to_be_bytes());
        chunk.extend_from_slice(&(total as u16).to_be_bytes());
        chunk.extend_from_slice(part);
        out.push(chunk);
    }
    Ok(out)
}

/// In-order reassembler (single slot). Feed every `ChannelData` payload.
#[derive(Debug, Default)]
pub struct Reassembler {
    slot: Option<Slot>,
}

#[derive(Debug)]
struct Slot {
    frame_id: u32,
    total: u16,
    received: u16,
    buf: Vec<u8>,
    first_chunk_at: std::time::Instant,
}

impl Reassembler {
    /// Feed one chunk. Returns `Some(frame)` when the last chunk landed.
    /// Review hardening: every structural claim is validated — per-chunk
    /// payload ≤ `CHUNK_SIZE - HEADER`, the declared `total` must stay
    /// consistent across the frame's chunks, and the projected total may
    /// never exceed `MAX_FRAME` (checked BEFORE the append, so a hostile
    /// chunk never gets copied into the buffer).
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Option<Vec<u8>>, FragError> {
        if chunk.len() < HEADER || chunk[0] != 0x01 {
            return Err(FragError::Protocol("bad chunk header".into()));
        }
        let frame_id = u32::from_be_bytes([chunk[1], chunk[2], chunk[3], chunk[4]]);
        let idx = u16::from_be_bytes([chunk[5], chunk[6]]);
        let total = u16::from_be_bytes([chunk[7], chunk[8]]);
        if total == 0 || idx >= total {
            return Err(FragError::Protocol("bad chunk index/total".into()));
        }
        let payload = &chunk[HEADER..];
        if payload.len() > CHUNK_SIZE - HEADER {
            return Err(FragError::Protocol(format!(
                "chunk payload {} over fragment size",
                payload.len()
            )));
        }

        match &mut self.slot {
            None => {
                if idx != 0 {
                    return Err(FragError::Protocol(format!(
                        "first chunk of frame {} has idx {}",
                        frame_id, idx
                    )));
                }
                // A legal sender's `total` satisfies
                // `(total-1)*cap < len <= MAX_FRAME`, so only the MINIMUM
                // size the count can represent is checkable here — the last
                // chunk is legitimately short, so projecting `total*cap`
                // (as this check once did) rejected valid 2,096,001..=2 MiB
                // frames (issue #15 F12). The running byte total stays
                // enforced per-chunk below ("reassembly over max frame").
                let min_bytes = (total as usize - 1) * (CHUNK_SIZE - HEADER) + 1;
                if min_bytes > MAX_FRAME {
                    return Err(FragError::Protocol(format!(
                        "frame {} chunk count {} over max frame",
                        frame_id, total
                    )));
                }
                self.slot = Some(Slot {
                    frame_id,
                    total,
                    received: 1,
                    buf: payload.to_vec(),
                    first_chunk_at: std::time::Instant::now(),
                });
            }
            Some(slot) => {
                if slot.frame_id != frame_id {
                    return Err(FragError::Protocol(format!(
                        "interleaved frame {} while {} incomplete",
                        frame_id, slot.frame_id
                    )));
                }
                if total != slot.total {
                    return Err(FragError::Protocol(format!(
                        "chunk total changed mid-frame ({} then {})",
                        slot.total, total
                    )));
                }
                if idx != slot.received {
                    return Err(FragError::Protocol(format!(
                        "out-of-order chunk {} (expected {}) on ordered channel",
                        idx, slot.received
                    )));
                }
                if slot.buf.len() + payload.len() > MAX_FRAME {
                    return Err(FragError::Protocol("reassembly over max frame".into()));
                }
                slot.received += 1;
                slot.buf.extend_from_slice(payload);
            }
        }

        let slot = self.slot.as_ref().unwrap();
        if slot.received == slot.total {
            let done = self.slot.take().unwrap();
            return Ok(Some(done.buf));
        }
        Ok(None)
    }

    /// Call on a timer; a stalled incomplete frame is a path failure.
    pub fn check_timeout(&mut self, now: std::time::Instant) -> Result<(), FragError> {
        if let Some(slot) = &self.slot {
            let elapsed = now.duration_since(slot.first_chunk_at);
            if elapsed > FRAGMENT_TIMEOUT {
                return Err(FragError::Timeout(slot.frame_id, elapsed));
            }
        }
        Ok(())
    }

    pub fn partial_pending(&self) -> bool {
        self.slot.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_small_frame_into_one_chunk() {
        let chunks = fragment(b"hello", 7).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(&chunks[0][HEADER..], b"hello");
        assert_eq!(u32::from_be_bytes(chunks[0][1..5].try_into().unwrap()), 7);
        assert_eq!(u16::from_be_bytes(chunks[0][5..7].try_into().unwrap()), 0);
        assert_eq!(u16::from_be_bytes(chunks[0][7..9].try_into().unwrap()), 1);
    }

    #[test]
    fn round_trip_multichunk_frame() {
        let frame: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        let chunks = fragment(&frame, 42).unwrap();
        assert_eq!(
            chunks.len(),
            (300_000f64 / (CHUNK_SIZE - HEADER) as f64).ceil() as usize
        );
        let mut re = Reassembler::default();
        for (i, c) in chunks.iter().enumerate() {
            let out = re.feed(c).unwrap();
            if i + 1 == chunks.len() {
                assert_eq!(out.unwrap(), frame);
            } else {
                assert!(out.is_none());
            }
        }
    }

    #[test]
    fn rejects_empty_and_oversize() {
        assert!(fragment(b"", 1).is_err());
        let big = vec![0u8; MAX_FRAME + 1];
        assert!(matches!(fragment(&big, 1), Err(FragError::TooLarge(_, _))));
    }

    #[test]
    fn rejects_interleave_and_order_violations() {
        let a = fragment(&[1u8; 40_000], 1).unwrap();
        let b = fragment(&[2u8; 40_000], 2).unwrap();
        let mut re = Reassembler::default();
        re.feed(&a[0]).unwrap();
        assert!(matches!(re.feed(&b[0]), Err(FragError::Protocol(_))));
        let mut re = Reassembler::default();
        assert!(matches!(re.feed(&a[1]), Err(FragError::Protocol(_))));
    }

    /// Review: hostile chunk claims — oversized payload, mid-frame total
    /// change, projected total over MAX_FRAME — are protocol failures.
    #[test]
    fn rejects_hostile_chunk_claims() {
        // Oversized single chunk payload (> CHUNK_SIZE - HEADER).
        let mut big = vec![0x01u8];
        big.extend_from_slice(&1u32.to_be_bytes());
        big.extend_from_slice(&0u16.to_be_bytes());
        big.extend_from_slice(&1u16.to_be_bytes());
        big.extend_from_slice(&[0u8; CHUNK_SIZE]);
        let mut re = Reassembler::default();
        assert!(matches!(re.feed(&big), Err(FragError::Protocol(_))));

        // Mid-frame total change: chunk 0 says total=2, chunk 1 claims 3.
        let a = fragment(&[7u8; 3 * (CHUNK_SIZE - HEADER) / 2], 5).unwrap();
        let mut re = Reassembler::default();
        re.feed(&a[0]).unwrap();
        let mut forged = a[1].clone();
        forged[7..9].copy_from_slice(&3u16.to_be_bytes());
        assert!(matches!(re.feed(&forged), Err(FragError::Protocol(_))));

        // Projected total over MAX_FRAME: total = u16::MAX chunks.
        let mut claim = vec![0x01u8];
        claim.extend_from_slice(&9u32.to_be_bytes());
        claim.extend_from_slice(&0u16.to_be_bytes());
        claim.extend_from_slice(&u16::MAX.to_be_bytes());
        claim.extend_from_slice(&[0u8; 16]);
        let mut re = Reassembler::default();
        assert!(matches!(re.feed(&claim), Err(FragError::Protocol(_))));
    }

    /// Issue #15 F12: the receiver once projected `total*cap` and rejected
    /// legal frames whose last chunk is short (2,096,001..=2 MiB). The
    /// minimum-size check must admit them; one byte over still refuses at
    /// the sender.
    #[test]
    fn round_trip_exact_max_frame_boundaries() {
        for len in [
            (MAX_FRAME / (CHUNK_SIZE - HEADER)) * (CHUNK_SIZE - HEADER) + 1, // first len needing the extra (129th) chunk
            MAX_FRAME,
        ] {
            let frame = vec![0xa5u8; len];
            let chunks = fragment(&frame, 3).unwrap();
            let mut re = Reassembler::default();
            let mut out = None;
            for c in &chunks {
                out = re.feed(c).unwrap();
            }
            assert_eq!(out.unwrap().len(), len, "len {len} must reassemble");
        }
        let over = vec![0u8; MAX_FRAME + 1];
        assert!(matches!(
            fragment(&over, 3),
            Err(FragError::TooLarge(_, _))
        ));
    }

    #[test]
    fn timeout_surfaces_for_stalled_frame() {
        let a = fragment(&[1u8; 40_000], 9).unwrap();
        let mut re = Reassembler::default();
        re.feed(&a[0]).unwrap();
        assert!(re.partial_pending());
        let later =
            std::time::Instant::now() + FRAGMENT_TIMEOUT + std::time::Duration::from_secs(1);
        assert!(matches!(
            re.check_timeout(later),
            Err(FragError::Timeout(9, _))
        ));
        assert!(re.check_timeout(std::time::Instant::now()).is_ok());
    }
}
