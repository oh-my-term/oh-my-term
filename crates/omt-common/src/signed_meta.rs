//! Canonical signed-meta payload encoding, NFC normalization, digest.
//! Spec: (archived specs, see git history) §6.2.

use crate::identity_signature::IdentityPublicKey;
use thiserror::Error;

/// Fixed ASCII domain tag. MUST be the first field of every signed payload in
/// this protocol. Separates this flow from other Ed25519 signatures on the
/// same omtc key (e.g. the `"omt-v3-rename\0"` user-intent signature).
pub const DOMAIN_TAG: &[u8] = b"omt-v3-signed-meta\0";

/// Maximum length for canonicalized value (bytes, post-NFC). Larger values
/// MUST use a content-hash-addressed store (§6.2 constraint).
pub const MAX_VALUE_LEN: usize = 4096;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SignedMetaError {
    #[error("identifier must be ASCII [A-Za-z0-9._-]+ and 1..=64 bytes: {0:?}")]
    BadIdentifier(String),
    #[error("value exceeds MAX_VALUE_LEN ({MAX_VALUE_LEN}): {0} bytes")]
    ValueTooLarge(usize),
    #[error("signature verification failed")]
    BadSignature,
    #[error("stale rev: got {got}, have {have}")]
    StaleRev { got: u64, have: u64 },
    #[error("ed25519 error: {0}")]
    Ed25519(String),
}

/// Validate ASCII identifier (scope, scope_id, field). Reject control chars,
/// non-ASCII, empty, overlong.
pub fn validate_ident(s: &str) -> Result<(), SignedMetaError> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(SignedMetaError::BadIdentifier(s.to_string()));
    }
    for &b in bytes {
        let ok = b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-';
        if !ok {
            return Err(SignedMetaError::BadIdentifier(s.to_string()));
        }
    }
    Ok(())
}

use unicode_normalization::UnicodeNormalization;

/// Build the canonical signing payload. Layout (§6.2):
///
/// ```text
/// "omt-v3-signed-meta\0"              (fixed domain tag — FIRST FIELD)
///  || u16BE(len(scope))     || scope
///  || u16BE(len(scope_id))  || scope_id
///  || u16BE(len(field))     || field
///  || u64BE(rev)
///  || i64BE(issued_at)
///  || u32BE(len(NFC(value)))|| NFC(value)
/// ```
///
/// `scope`, `scope_id`, `field` validated as ASCII idents. `value` NFC-normalized.
/// NFC-normalize a UTF-8 value for signed_meta. Non-UTF-8 bytes pass through
/// unchanged (opaque payload — permitted for non-string fields).
///
/// Signers MUST persist `nfc_value(input)` as the entry's `value` so
/// `entry.value` matches the bytes that were signed. Skipping this would let
/// NFC and NFD variants of the same name coexist as "different" entries while
/// both verifying (canonical_payload re-normalizes). Exposed publicly so omtc-
/// side signers can call it before `make_entry`.
pub fn nfc_value(value: &[u8]) -> Vec<u8> {
    match std::str::from_utf8(value) {
        Ok(s) => s.nfc().collect::<String>().into_bytes(),
        Err(_) => value.to_vec(),
    }
}

pub fn canonical_payload(
    scope: &str,
    scope_id: &str,
    field: &str,
    value: &[u8],
    rev: u64,
    issued_at: i64,
) -> Result<Vec<u8>, SignedMetaError> {
    validate_ident(scope)?;
    validate_ident(scope_id)?;
    validate_ident(field)?;

    let nfc_value: Vec<u8> = nfc_value(value);
    if nfc_value.len() > MAX_VALUE_LEN {
        return Err(SignedMetaError::ValueTooLarge(nfc_value.len()));
    }

    let mut buf = Vec::with_capacity(
        DOMAIN_TAG.len()
            + 2
            + scope.len()
            + 2
            + scope_id.len()
            + 2
            + field.len()
            + 8
            + 8
            + 4
            + nfc_value.len(),
    );
    buf.extend_from_slice(DOMAIN_TAG);
    buf.extend_from_slice(&(scope.len() as u16).to_be_bytes());
    buf.extend_from_slice(scope.as_bytes());
    buf.extend_from_slice(&(scope_id.len() as u16).to_be_bytes());
    buf.extend_from_slice(scope_id.as_bytes());
    buf.extend_from_slice(&(field.len() as u16).to_be_bytes());
    buf.extend_from_slice(field.as_bytes());
    buf.extend_from_slice(&rev.to_be_bytes());
    buf.extend_from_slice(&issued_at.to_be_bytes());
    buf.extend_from_slice(&(nfc_value.len() as u32).to_be_bytes());
    buf.extend_from_slice(&nfc_value);
    Ok(buf)
}

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};

/// Sign a signed-meta entry with the provided Ed25519 signing key.
/// Returns the 64-byte signature.
pub fn sign_entry(
    sk: &SigningKey,
    scope: &str,
    scope_id: &str,
    field: &str,
    value: &[u8],
    rev: u64,
    issued_at: i64,
) -> Result<[u8; 64], SignedMetaError> {
    let payload = canonical_payload(scope, scope_id, field, value, rev, issued_at)?;
    Ok(sk.sign(&payload).to_bytes())
}

/// Verify a signed-meta entry. Returns `Ok(())` if the signature is valid.
#[allow(clippy::too_many_arguments)]
pub fn verify_entry(
    vk: &VerifyingKey,
    scope: &str,
    scope_id: &str,
    field: &str,
    value: &[u8],
    rev: u64,
    issued_at: i64,
    sig: &[u8],
) -> Result<(), SignedMetaError> {
    if sig.len() != 64 {
        return Err(SignedMetaError::BadSignature);
    }
    let payload = canonical_payload(scope, scope_id, field, value, rev, issued_at)?;
    IdentityPublicKey::Ed25519(*vk)
        .verify(&payload, sig)
        .then_some(())
        .ok_or(SignedMetaError::BadSignature)
}

use sha2::{Digest, Sha256};

/// Compute the scope digest: SHA-256 over the sorted concatenation of all
/// signatures in the scope. Order-independent because we sort.
pub fn compute_scope_digest(sigs: &[[u8; 64]]) -> [u8; 32] {
    let mut sorted: Vec<&[u8; 64]> = sigs.iter().collect();
    sorted.sort_by(|a, b| a.as_slice().cmp(b.as_slice()));
    let mut h = Sha256::new();
    for s in sorted {
        h.update(s);
    }
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_payload_starts_with_domain_tag() {
        let p =
            canonical_payload("session", "sid1", "name", b"hello", 1, 1_700_000_000_000).unwrap();
        assert!(
            p.starts_with(DOMAIN_TAG),
            "payload must start with domain tag"
        );
        assert_eq!(&p[..DOMAIN_TAG.len()], DOMAIN_TAG);
    }

    #[test]
    fn canonical_payload_nfc_normalizes_value() {
        // "é" can be encoded as NFC (1 codepoint, 2 bytes) or NFD ("e" + combining acute, 3 bytes).
        // After NFC normalization both MUST produce the same payload.
        let nfc = "caf\u{00E9}"; // U+00E9 (precomposed)
        let nfd = "cafe\u{0301}"; // e + U+0301 (combining acute)
        assert_ne!(
            nfc.as_bytes(),
            nfd.as_bytes(),
            "precondition: differ before NFC"
        );
        let p1 = canonical_payload("session", "s", "name", nfc.as_bytes(), 1, 1).unwrap();
        let p2 = canonical_payload("session", "s", "name", nfd.as_bytes(), 1, 1).unwrap();
        assert_eq!(p1, p2, "NFC normalization MUST make them equal");
    }

    #[test]
    fn canonical_payload_rejects_bad_ident() {
        assert!(canonical_payload("sess ion", "s", "name", b"v", 1, 1).is_err());
        assert!(canonical_payload("session", "", "name", b"v", 1, 1).is_err());
        assert!(canonical_payload("session", "s", "na me", b"v", 1, 1).is_err());
    }

    #[test]
    fn canonical_payload_rejects_oversize_value() {
        let big = vec![b'x'; MAX_VALUE_LEN + 1];
        assert!(matches!(
            canonical_payload("session", "s", "name", &big, 1, 1),
            Err(SignedMetaError::ValueTooLarge(_))
        ));
    }

    #[test]
    fn canonical_payload_field_ordering_is_fixed() {
        // Swap rev and issued_at: verify payload differs (detects field-order bug).
        let p1 = canonical_payload("session", "s", "name", b"v", 1, 2).unwrap();
        let p2 = canonical_payload("session", "s", "name", b"v", 2, 1).unwrap();
        assert_ne!(p1, p2);
    }

    use ed25519_dalek::{Signer, SigningKey};

    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[0x42u8; 32])
    }

    #[test]
    fn sign_verify_roundtrip() {
        let sk = test_key();
        let vk = sk.verifying_key();
        let sig = sign_entry(&sk, "session", "s1", "name", b"prod-db", 1, 42).unwrap();
        assert!(verify_entry(&vk, "session", "s1", "name", b"prod-db", 1, 42, &sig).is_ok());
    }

    #[test]
    fn verify_rejects_tampered_value() {
        let sk = test_key();
        let vk = sk.verifying_key();
        let sig = sign_entry(&sk, "session", "s1", "name", b"prod-db", 1, 42).unwrap();
        assert!(matches!(
            verify_entry(&vk, "session", "s1", "name", b"prod-db-admin", 1, 42, &sig),
            Err(SignedMetaError::BadSignature)
        ));
    }

    #[test]
    fn verify_rejects_tampered_rev() {
        let sk = test_key();
        let vk = sk.verifying_key();
        let sig = sign_entry(&sk, "session", "s1", "name", b"v", 1, 42).unwrap();
        assert!(verify_entry(&vk, "session", "s1", "name", b"v", 2, 42, &sig).is_err());
    }

    #[test]
    fn digest_is_deterministic_and_order_independent() {
        let sigs_a: Vec<[u8; 64]> = vec![[0x11u8; 64], [0x22u8; 64], [0x33u8; 64]];
        let sigs_b: Vec<[u8; 64]> = vec![[0x33u8; 64], [0x11u8; 64], [0x22u8; 64]];
        assert_eq!(compute_scope_digest(&sigs_a), compute_scope_digest(&sigs_b));
    }

    #[test]
    fn digest_detects_silent_deletion() {
        let full: Vec<[u8; 64]> = vec![[0x11u8; 64], [0x22u8; 64], [0x33u8; 64]];
        let truncated: Vec<[u8; 64]> = vec![[0x11u8; 64], [0x22u8; 64]];
        assert_ne!(
            compute_scope_digest(&full),
            compute_scope_digest(&truncated)
        );
    }

    #[test]
    fn digest_empty_scope_is_well_defined() {
        let empty: Vec<[u8; 64]> = vec![];
        let d = compute_scope_digest(&empty);
        // Well-known SHA-256("") = e3b0c4...
        assert_eq!(d.len(), 32);
    }

    #[test]
    fn domain_tag_separates_from_other_flows() {
        // A signature produced over the rename-flow payload
        // ("omt-v3-rename\0" || sid || name) MUST NOT verify as a signed-meta
        // entry, even though the same key signs both.
        let sk = test_key();
        let vk = sk.verifying_key();
        let sid = "s1";
        let name = b"evil-name";
        let mut rename_payload = Vec::new();
        rename_payload.extend_from_slice(b"omt-v3-rename\0");
        rename_payload.extend_from_slice(sid.as_bytes());
        rename_payload.extend_from_slice(name);
        let rename_sig = sk.sign(&rename_payload).to_bytes();

        // Try to pass it off as a name-field signed-meta signature:
        assert!(matches!(
            verify_entry(&vk, "session", sid, "name", name, 1, 0, &rename_sig),
            Err(SignedMetaError::BadSignature)
        ));
    }
}
