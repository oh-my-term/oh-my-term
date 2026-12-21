//! First-install trust code derived from the omtc Ed25519 identity key.
//!
//! The code is a 128-bit public fingerprint. It is displayed locally by omtc
//! and recomputed locally by omta from `AUTH_REPLY.pubkey_raw`; it never needs
//! a challenge/response exchange or a stored bootstrap secret.

use sha2::{Digest, Sha256};

const TRUST_CODE_DOMAIN: &[u8] = b"omt-bootstrap-identity-v1";
const CROCKFORD_BASE32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Compute the 26-character Crockford Base32 trust code for an Ed25519 public
/// key. The first 128 bits of a domain-separated SHA-256 digest are retained.
pub fn compute_bootstrap_trust_code(pubkey: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(TRUST_CODE_DOMAIN);
    hasher.update(pubkey);
    let digest = hasher.finalize();
    crockford_base32_128(&digest[..16])
}

/// Format a normalized 26-character code for human entry.
pub fn format_bootstrap_trust_code(code: &str) -> String {
    debug_assert_eq!(code.len(), 26);
    format!(
        "{}-{}-{}-{}-{}",
        &code[0..5],
        &code[5..10],
        &code[10..15],
        &code[15..20],
        &code[20..26]
    )
}

fn crockford_base32_128(bytes: &[u8]) -> String {
    debug_assert_eq!(bytes.len(), 16);
    let mut out = String::with_capacity(26);
    let mut buffer = 0u16;
    let mut bits = 0u8;

    for &byte in bytes {
        buffer = (buffer << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = ((buffer >> bits) & 0x1f) as usize;
            out.push(CROCKFORD_BASE32[index] as char);
            buffer &= (1u16 << bits) - 1;
        }
    }
    if bits > 0 {
        let index = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(CROCKFORD_BASE32[index] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_stack_vector_is_stable() {
        let mut pubkey = [0u8; 32];
        for (index, byte) in pubkey.iter_mut().enumerate() {
            *byte = index as u8;
        }
        assert_eq!(
            compute_bootstrap_trust_code(&pubkey),
            "FM7NACS135VV46EHFGBQCG6G94"
        );
    }

    #[test]
    fn code_has_128_bit_crockford_shape() {
        let code = compute_bootstrap_trust_code(&[7u8; 32]);
        assert_eq!(code.len(), 26);
        assert!(
            code.bytes().all(|byte| CROCKFORD_BASE32.contains(&byte)),
            "unexpected Crockford character in {code}"
        );
    }

    #[test]
    fn different_identity_keys_have_different_codes() {
        assert_ne!(
            compute_bootstrap_trust_code(&[1u8; 32]),
            compute_bootstrap_trust_code(&[2u8; 32])
        );
    }

    #[test]
    fn human_format_uses_stable_groups() {
        assert_eq!(
            format_bootstrap_trust_code("FM7NACS135VV46EHFGBQCG6G94"),
            "FM7NA-CS135-VV46E-HFGBQ-CG6G94"
        );
    }
}
