//! Binary frame codec for the v3 zero-trust protocol.
//!
//! Wire format: `[hdr_len: 2B u16BE][header: protobuf][body: opaque bytes]`
//!
//! All three components (omts, omtc, browser) share this codec.

use prost::Message;

use crate::proto::Header;

/// Maximum allowed frame size (2 MiB).
pub const MAX_FRAME_SIZE: usize = 2 * 1024 * 1024;

/// Errors that can occur when decoding a binary frame.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame too short: need at least 2 bytes, got {0}")]
    TooShort(usize),
    #[error("frame truncated: header claims {expected} bytes but only {actual} available")]
    Truncated { expected: usize, actual: usize },
    #[error("frame size {0} exceeds maximum {MAX_FRAME_SIZE}")]
    OversizedFrame(usize),
    #[error("protobuf decode error: {0}")]
    ProtoDecode(#[from] prost::DecodeError),
    #[error("decompression error: {0}")]
    DecompressError(String),
    #[error("unsupported compression algorithm: {0}")]
    UnsupportedCompression(u8),
}

/// Encode a `Header` + opaque body into the v3 binary frame format.
///
/// Wire format: `[hdr_len: 2B u16BE][header: protobuf][body: bytes]`
pub fn encode_frame(header: &Header, body: &[u8]) -> Vec<u8> {
    let header_bytes = header.encode_to_vec();
    let hdr_len = header_bytes.len() as u16;
    let mut frame = Vec::with_capacity(2 + header_bytes.len() + body.len());
    frame.extend_from_slice(&hdr_len.to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(body);
    frame
}

/// Decode a v3 binary frame into `(Header, header_bytes, body)`.
///
/// Returns the header struct, the raw header bytes (useful as AAD for AEAD), and
/// the body slice — all borrowing from the input `frame` slice.
pub fn decode_frame(frame: &[u8]) -> Result<(Header, &[u8], &[u8]), FrameError> {
    if frame.len() < 2 {
        return Err(FrameError::TooShort(frame.len()));
    }
    if frame.len() > MAX_FRAME_SIZE {
        return Err(FrameError::OversizedFrame(frame.len()));
    }
    let hdr_len = u16::from_be_bytes([frame[0], frame[1]]) as usize;
    if frame.len() < 2 + hdr_len {
        return Err(FrameError::Truncated {
            expected: hdr_len,
            actual: frame.len() - 2,
        });
    }
    let header_bytes = &frame[2..2 + hdr_len];
    let body = &frame[2 + hdr_len..];
    let header = Header::decode(header_bytes)?;
    Ok((header, header_bytes, body))
}

/// Construct a 12-byte AES-GCM nonce from a sender ID and sequence number.
///
/// Layout: `[sender_id: 4B u32BE][seq: 8B u64BE]` = 12 bytes total.
pub fn construct_nonce(sender_id: u32, seq: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0..4].copy_from_slice(&sender_id.to_be_bytes());
    nonce[4..12].copy_from_slice(&seq.to_be_bytes());
    nonce
}

/// Compression algorithm identifiers (first byte of encrypted body).
pub const COMP_NONE: u8 = 0;
pub const COMP_LZ4: u8 = 1;

/// Compress body if beneficial. Returns (comp_byte, payload).
///
/// Compression is applied only when body > 256 bytes AND compression saves >= 10%.
/// The comp_byte is prepended as the first byte of the returned payload by the caller
/// (i.e., encrypted body = [comp_byte] + payload).
pub fn compress_body(body: &[u8]) -> (u8, Vec<u8>) {
    if body.len() <= 256 {
        return (COMP_NONE, body.to_vec());
    }
    let compressed = lz4_flex::compress_prepend_size(body);
    if compressed.len() < body.len() * 9 / 10 {
        (COMP_LZ4, compressed)
    } else {
        (COMP_NONE, body.to_vec())
    }
}

/// Decompress body after decryption. First byte is comp algorithm.
pub fn decompress_body(data: &[u8]) -> Result<Vec<u8>, FrameError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    match data[0] {
        COMP_NONE => Ok(data[1..].to_vec()),
        COMP_LZ4 => {
            // Check declared size before decompression (first 4 bytes LE)
            if data.len() < 5 {
                return Err(FrameError::DecompressError("LZ4 data too short".into()));
            }
            let declared_size = u32::from_le_bytes([data[1], data[2], data[3], data[4]]) as usize;
            if declared_size > 16 * 1024 * 1024 {
                return Err(FrameError::DecompressError(format!(
                    "LZ4 declared size {} exceeds 16 MB limit",
                    declared_size
                )));
            }
            lz4_flex::decompress_size_prepended(&data[1..])
                .map_err(|e| FrameError::DecompressError(e.to_string()))
        }
        other => Err(FrameError::UnsupportedCompression(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_roundtrip_simple() {
        let header = Header {
            sid: "sess-1".into(),
            r#type: 0, // TYPE_OUTPUT
            kv: 42,
            seq: 100,
            sender_id: 1,
            ..Default::default()
        };
        let body = b"encrypted-content-here";

        let frame = encode_frame(&header, body);
        let (decoded_header, header_bytes, decoded_body) = decode_frame(&frame).unwrap();

        assert_eq!(decoded_header.sid, "sess-1");
        assert_eq!(decoded_header.kv, 42);
        assert_eq!(decoded_header.seq, 100);
        assert_eq!(decoded_body, body);
        let re_decoded = Header::decode(header_bytes).unwrap();
        assert_eq!(re_decoded.sid, "sess-1");
    }

    #[test]
    fn test_empty_body() {
        let header = Header {
            sid: "s".into(),
            r#type: 7, // TYPE_AUTH
            ..Default::default()
        };
        let frame = encode_frame(&header, &[]);
        let (_, _, body) = decode_frame(&frame).unwrap();
        assert!(body.is_empty());
    }

    #[test]
    fn test_frame_too_short() {
        assert!(matches!(decode_frame(&[]), Err(FrameError::TooShort(0))));
        assert!(matches!(decode_frame(&[0]), Err(FrameError::TooShort(1))));
    }

    #[test]
    fn test_frame_truncated() {
        let frame = [0u8, 100, 0, 0];
        assert!(matches!(
            decode_frame(&frame),
            Err(FrameError::Truncated { .. })
        ));
    }

    #[test]
    fn test_nonce_construction() {
        let sender_id: u32 = 0x01020304;
        let seq: u64 = 0x05060708090A0B0C;
        let nonce = construct_nonce(sender_id, seq);

        assert_eq!(nonce.len(), 12);
        assert_eq!(&nonce[0..4], &[0x01, 0x02, 0x03, 0x04]);
        assert_eq!(
            &nonce[4..12],
            &[0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C]
        );
    }

    #[test]
    fn test_compress_small_body_no_compression() {
        let body = b"small body";
        let (comp, payload) = compress_body(body);
        assert_eq!(comp, COMP_NONE);
        assert_eq!(payload, body);
    }

    #[test]
    fn test_compress_large_repetitive_body() {
        let body = vec![b'A'; 1000];
        let (comp, payload) = compress_body(&body);
        assert_eq!(comp, COMP_LZ4);
        assert!(
            payload.len() < body.len(),
            "compressed should be smaller than original"
        );
    }

    #[test]
    fn test_roundtrip_compression() {
        let body = vec![b'A'; 1000];
        let (comp, payload) = compress_body(&body);

        // Build the encrypted-body layout: [comp_byte] + payload
        let mut encrypted_body = Vec::with_capacity(1 + payload.len());
        encrypted_body.push(comp);
        encrypted_body.extend_from_slice(&payload);

        let recovered = decompress_body(&encrypted_body).unwrap();
        assert_eq!(recovered, body);
    }
}
