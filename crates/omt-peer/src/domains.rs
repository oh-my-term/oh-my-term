//! KDF / HMAC / signature domain separation for the peer-transfer protocol.
//!
//! Every label here is registered in `release/docs/kdf-domains.md`. Changing a
//! label (or the byte layout it prefixes) is a wire-breaking change and must
//! bump [`crate::PROTOCOL`] and the fixed test vectors in `wire`/`handshake`.

use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub const DOMAIN_PEER_ID: &[u8] = b"omt-peer-id-v1\0";
pub const DOMAIN_PEER_FP: &[u8] = b"omt-peer-fp-v1\0";
pub const DOMAIN_HS: &[u8] = b"omt-peer-hs-v1\0";
pub const DOMAIN_HS_KEY: &[u8] = b"omt-peer-hs-key-v1";
pub const DOMAIN_TRANSPORT: &[u8] = b"omt-peer-transport-v1";
pub const DOMAIN_SAS: &[u8] = b"omt-peer-sas-v1";
pub const DOMAIN_SAS_COMMIT: &[u8] = b"omt-peer-sas-commit-v1\0";
pub const DOMAIN_HS_AUTH: &[u8] = b"omt-peer-hs-auth-v1\0";
pub const DOMAIN_HS_AEAD: &[u8] = b"omt-peer-hs-aead-v1\0";
pub const DOMAIN_ACCOUNT_CERT: &[u8] = b"omt-peer-account-cert-v1\0";
pub const DOMAIN_POP: &[u8] = b"omt-peer-pop-v1\0";
pub const DOMAIN_WS_AUTH: &[u8] = b"omt-peer-ws-auth-v1\0";
pub const DOMAIN_SIGNAL: &[u8] = b"omt-peer-signal-v1\0";
pub const DOMAIN_SIGNAL_SEAL: &[u8] = b"omt-peer-signal-seal-v1";
pub const DOMAIN_LAN_TAG: &[u8] = b"omt-peer-lan-tag-v1\0";
pub const DOMAIN_HELLO_GATE: &[u8] = b"omt-peer-hello-gate-v1\0";
pub const DOMAIN_OWNER: &[u8] = b"omt-peer-owner-v1\0";

/// SHA-256 over the concatenation of `parts`.
pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// Lowercase hex encoding, used for stable JSON keys.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// HKDF-SHA256 expand of `length` bytes.
pub fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[&[u8]], length: usize) -> Vec<u8> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut info_buf = Vec::new();
    for part in info {
        info_buf.extend_from_slice(part);
    }
    let mut out = vec![0u8; length];
    hk.expand(&info_buf, &mut out)
        .expect("HKDF output length is bounded by the caller");
    out
}

pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// Constant-time byte comparison for tags and MACs.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hkdf_is_deterministic_and_domain_separated() {
        let a = hkdf_sha256(b"ikm", DOMAIN_TRANSPORT, &[b"info", b"i2r"], 32);
        let b = hkdf_sha256(b"ikm", DOMAIN_TRANSPORT, &[b"info", b"r2i"], 32);
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert_eq!(
            a,
            hkdf_sha256(b"ikm", DOMAIN_TRANSPORT, &[b"info", b"i2r"], 32)
        );
    }

    #[test]
    fn constant_time_eq_matches_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
