//! Browser-signed rename-intent envelope for `Type{Device,Session}RenameRequest`.
//!
//! Closes the residual gap from issue #65 / codex review (issue #66): omts
//! could craft arbitrary `RenameRequestBody` frames at `kv = 0` and omtc
//! would dutifully sign a `SignedMetaEntry` for whatever `new_name` arrived.
//! The ack signature attested "omtc complied" but not "the user requested."
//!
//! With this envelope, the browser signs the rename intent under a
//! per-session Ed25519 user key; omtc verifies the signature against the
//! authorized user pubkey (via the per-session `trusted_users` map populated
//! at `TypeAuth` time) before producing its own ack signature.
//!
//! ## qwen3.6 review blockers (all addressed in this layer)
//!
//! - **Q12 / canonicalization**: NFC-normalize + trim `new_value` *inside*
//!   `canonical_intent_message` so the bytes the browser signs are byte-equal
//!   to the bytes omtc later signs into the `SignedMetaEntry`. Without this,
//!   `"  prod-db  "` signed by the user becomes `"prod-db"` when omtc trims,
//!   and omtc would attest a value the user never authorized.
//! - **Q4 / verify_strict**: use ed25519_dalek's `verify_strict` to reject
//!   malleable signatures (small-order R component).
//! - **Q1 / length-prefix safety**: every variable-length field is bounded
//!   by an explicit length prefix sized to the field's maximum (u16 for
//!   ASCII idents validated <=64 bytes, u32 for `new_value` bounded by
//!   `MAX_NEW_VALUE_LEN`). No `as` truncation on lengths that could exceed
//!   the prefix capacity.

use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

/// Domain tag — fixed ASCII bytes that prefix every signed intent payload.
/// Separates this flow from other Ed25519 signatures over the same key.
/// MUST match the JS-side `DOMAIN_TAG_RENAME_INTENT` constant byte-for-byte.
pub const DOMAIN_TAG: &[u8] = b"omt-v3-rename-intent\0";

/// Maximum NFC-normalized + trimmed `new_value` length, post-canonicalization.
/// Mirrors `signed_meta::MAX_VALUE_LEN` so the eventual `SignedMetaEntry`
/// over the same value never exceeds its own bound.
pub const MAX_NEW_VALUE_LEN: usize = 4096;

/// Nonce length — fixed 16 bytes (128-bit collision space).
pub const NONCE_LEN: usize = 16;

/// Maximum tolerated clock skew between browser `issued_at` and omtc local
/// clock. 5 minutes covers transient offline periods (sleeping laptop) without
/// opening a wide replay window. qwen Q2 — accepted.
pub const ISSUED_AT_SKEW_SECS: i64 = 300;

/// Ed25519 raw key/signature lengths (mirror ed25519-dalek constants without
/// pulling the dependency into the canonicalization layer).
pub const PUBKEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RenameIntentError {
    #[error("scope identifier rejected: must be ASCII [A-Za-z0-9._-]+ and 1..=64 bytes: {0:?}")]
    BadScope(String),
    #[error("scope_id identifier rejected: must be ASCII [A-Za-z0-9._-]+ and 1..=64 bytes: {0:?}")]
    BadScopeId(String),
    #[error("field identifier rejected: must be ASCII [A-Za-z0-9._-]+ and 1..=64 bytes: {0:?}")]
    BadField(String),
    #[error("new_value canonicalized length {0} exceeds MAX_NEW_VALUE_LEN ({MAX_NEW_VALUE_LEN})")]
    NewValueTooLarge(usize),
    #[error("new_value is empty after NFC + trim")]
    NewValueEmpty,
    #[error("nonce length {0} != NONCE_LEN ({NONCE_LEN})")]
    BadNonceLen(usize),
    #[error("user_pubkey length {0} != PUBKEY_LEN ({PUBKEY_LEN})")]
    BadPubkeyLen(usize),
    #[error("signature length {0} != SIGNATURE_LEN ({SIGNATURE_LEN})")]
    BadSignatureLen(usize),
    #[error(
        "issued_at {issued_at} drifts from now {now} by more than {ISSUED_AT_SKEW_SECS}s (delta={delta}s)"
    )]
    IssuedAtSkew {
        issued_at: i64,
        now: i64,
        delta: i64,
    },
    #[error("Ed25519 signature verification failed (verify_strict)")]
    BadSignature,
    #[error(
        "scope mismatch: intent says {intent_scope:?}/{intent_scope_id:?}, expected {expected_scope:?}/{expected_scope_id:?}"
    )]
    ScopeMismatch {
        intent_scope: String,
        intent_scope_id: String,
        expected_scope: String,
        expected_scope_id: String,
    },
}

/// Validate ASCII identifier (scope, scope_id, field) — mirrors
/// `signed_meta::validate_ident`. Reject control chars, non-ASCII, empty,
/// overlong (>64 bytes).
fn validate_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// Canonicalize `new_value`: NFC-normalize then trim leading + trailing
/// ASCII whitespace. The bytes returned here are EXACTLY what the browser
/// signs and what omtc later passes to `signed_meta::canonical_payload` as
/// `value`. Both signers must produce byte-equal outputs.
///
/// Non-UTF-8 input passes through unchanged (matches `signed_meta::nfc_value`),
/// but trim is skipped because trim only makes sense for text.
pub fn canonicalize_new_value(input: &[u8]) -> Vec<u8> {
    match std::str::from_utf8(input) {
        Ok(s) => s.nfc().collect::<String>().trim().as_bytes().to_vec(),
        Err(_) => input.to_vec(),
    }
}

/// Build the canonical signing payload for a rename intent.
///
/// ```text
/// "omt-v3-rename-intent\0"
///  || u16BE(len(scope))               || scope
///  || u16BE(len(scope_id))            || scope_id
///  || u16BE(len(field))               || field
///  || u32BE(len(canonical(new_value)))|| canonical(new_value)
///  || u64BE(prior_rev)
///  || nonce(16B)                                         (fixed-len, no prefix)
///  || i64BE(issued_at)
/// ```
///
/// The browser and omtc MUST produce identical bytes. JS-side mirror lives
/// in `web/src/js/rename_intent.js::canonicalIntentMessage`.
pub fn canonical_intent_message(
    scope: &str,
    scope_id: &str,
    field: &str,
    new_value: &[u8],
    prior_rev: u64,
    nonce: &[u8],
    issued_at: i64,
) -> Result<Vec<u8>, RenameIntentError> {
    if !validate_ident(scope) {
        return Err(RenameIntentError::BadScope(scope.to_string()));
    }
    if !validate_ident(scope_id) {
        return Err(RenameIntentError::BadScopeId(scope_id.to_string()));
    }
    if !validate_ident(field) {
        return Err(RenameIntentError::BadField(field.to_string()));
    }
    if nonce.len() != NONCE_LEN {
        return Err(RenameIntentError::BadNonceLen(nonce.len()));
    }
    let cv = canonicalize_new_value(new_value);
    if cv.is_empty() {
        return Err(RenameIntentError::NewValueEmpty);
    }
    if cv.len() > MAX_NEW_VALUE_LEN {
        return Err(RenameIntentError::NewValueTooLarge(cv.len()));
    }

    let mut buf = Vec::with_capacity(
        DOMAIN_TAG.len()
            + 2
            + scope.len()
            + 2
            + scope_id.len()
            + 2
            + field.len()
            + 4
            + cv.len()
            + 8
            + NONCE_LEN
            + 8,
    );
    buf.extend_from_slice(DOMAIN_TAG);
    buf.extend_from_slice(&(scope.len() as u16).to_be_bytes());
    buf.extend_from_slice(scope.as_bytes());
    buf.extend_from_slice(&(scope_id.len() as u16).to_be_bytes());
    buf.extend_from_slice(scope_id.as_bytes());
    buf.extend_from_slice(&(field.len() as u16).to_be_bytes());
    buf.extend_from_slice(field.as_bytes());
    buf.extend_from_slice(&(cv.len() as u32).to_be_bytes());
    buf.extend_from_slice(&cv);
    buf.extend_from_slice(&prior_rev.to_be_bytes());
    buf.extend_from_slice(nonce);
    buf.extend_from_slice(&issued_at.to_be_bytes());
    Ok(buf)
}

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

/// Sign a rename intent with the provided Ed25519 signing key. Returns the
/// 64-byte signature over `canonical_intent_message(...)`.
#[allow(clippy::too_many_arguments)]
pub fn sign_intent(
    sk: &SigningKey,
    scope: &str,
    scope_id: &str,
    field: &str,
    new_value: &[u8],
    prior_rev: u64,
    nonce: &[u8],
    issued_at: i64,
) -> Result<[u8; SIGNATURE_LEN], RenameIntentError> {
    let payload = canonical_intent_message(
        scope, scope_id, field, new_value, prior_rev, nonce, issued_at,
    )?;
    Ok(sk.sign(&payload).to_bytes())
}

/// Verify a rename intent signature. Uses `verify_strict` to reject
/// malleable signatures (qwen Q4).
#[allow(clippy::too_many_arguments)]
pub fn verify_intent(
    vk: &VerifyingKey,
    scope: &str,
    scope_id: &str,
    field: &str,
    new_value: &[u8],
    prior_rev: u64,
    nonce: &[u8],
    issued_at: i64,
    sig: &[u8],
) -> Result<(), RenameIntentError> {
    if sig.len() != SIGNATURE_LEN {
        return Err(RenameIntentError::BadSignatureLen(sig.len()));
    }
    let sig_bytes: [u8; SIGNATURE_LEN] = sig
        .try_into()
        .map_err(|_| RenameIntentError::BadSignatureLen(sig.len()))?;
    let signature = Signature::from_bytes(&sig_bytes);
    let payload = canonical_intent_message(
        scope, scope_id, field, new_value, prior_rev, nonce, issued_at,
    )?;
    vk.verify_strict(&payload, &signature)
        .map_err(|_| RenameIntentError::BadSignature)
}

/// Check that an intent's `issued_at` is within `ISSUED_AT_SKEW_SECS` of
/// `now`. Returns `Err(IssuedAtSkew)` if the intent is too old or too far
/// in the future.
pub fn check_issued_at(issued_at: i64, now: i64) -> Result<(), RenameIntentError> {
    let delta = (now - issued_at).abs();
    if delta > ISSUED_AT_SKEW_SECS {
        Err(RenameIntentError::IssuedAtSkew {
            issued_at,
            now,
            delta,
        })
    } else {
        Ok(())
    }
}

/// Check that an intent's `(scope, scope_id)` matches what the omtc handler
/// expects (e.g., a device-rename intent must scope to this device's id).
/// qwen Q9 — closes the "omts forwards a rename intent for device A to
/// device B" attack surface.
pub fn check_scope_binding(
    intent_scope: &str,
    intent_scope_id: &str,
    expected_scope: &str,
    expected_scope_id: &str,
) -> Result<(), RenameIntentError> {
    if intent_scope == expected_scope && intent_scope_id == expected_scope_id {
        Ok(())
    } else {
        Err(RenameIntentError::ScopeMismatch {
            intent_scope: intent_scope.to_string(),
            intent_scope_id: intent_scope_id.to_string(),
            expected_scope: expected_scope.to_string(),
            expected_scope_id: expected_scope_id.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn fresh_keypair() -> SigningKey {
        {
            let mut b = [0u8; 32];
            getrandom::fill(&mut b).expect("entropy");
            SigningKey::from_bytes(&b)
        }
    }

    fn fresh_nonce() -> [u8; NONCE_LEN] {
        let mut n = [0u8; NONCE_LEN];
        getrandom::fill(&mut n).expect("entropy");
        n
    }

    // ── canonicalize_new_value ──────────────────────────────────────────────

    #[test]
    fn canonicalize_trims_ascii_whitespace() {
        assert_eq!(canonicalize_new_value(b"  prod-db  "), b"prod-db");
        assert_eq!(canonicalize_new_value(b"\tprod-db\n"), b"prod-db");
        assert_eq!(canonicalize_new_value(b"prod-db"), b"prod-db");
    }

    #[test]
    fn canonicalize_nfc_normalizes() {
        // "café" — NFC has 4 codepoints (é = U+00E9), NFD has 5 (e + U+0301).
        // After canonicalization both must produce identical bytes.
        let nfc = "café".as_bytes();
        let nfd = "cafe\u{0301}".as_bytes();
        assert_ne!(nfc, nfd, "NFC and NFD differ on the wire (sanity)");
        assert_eq!(
            canonicalize_new_value(nfc),
            canonicalize_new_value(nfd),
            "Q12 fix: NFC normalization must produce same bytes regardless of input form"
        );
    }

    #[test]
    fn canonicalize_passes_non_utf8_through() {
        // Lone surrogate bytes — invalid UTF-8. Must pass through unchanged
        // so opaque non-text fields still round-trip.
        let bad = vec![0xff, 0xfe, 0x00, 0x80];
        assert_eq!(canonicalize_new_value(&bad), bad);
    }

    // ── canonical_intent_message ────────────────────────────────────────────

    #[test]
    fn canonical_starts_with_domain_tag() {
        let n = fresh_nonce();
        let msg = canonical_intent_message("device", "abc", "name", b"hello", 7, &n, 1_700_000_000)
            .unwrap();
        assert!(
            msg.starts_with(DOMAIN_TAG),
            "domain tag must be the FIRST bytes: {:?}",
            &msg[..DOMAIN_TAG.len().min(msg.len())]
        );
        // Sanity: domain tag here is distinct from signed_meta's, so a sig
        // over a rename intent can never be replayed as a signed_meta entry.
        assert_ne!(DOMAIN_TAG, crate::signed_meta::DOMAIN_TAG);
    }

    #[test]
    fn canonical_q12_pretrim_matches_posttrim() {
        // The whole point: both forms produce identical bytes, so a browser
        // signing "  prod-db  " and an omtc signing "prod-db" produce the
        // same payload. Without pre-canonicalization, this would fail.
        let n = fresh_nonce();
        let untrimmed =
            canonical_intent_message("device", "d1", "name", b"  prod-db  ", 1, &n, 1_700_000_000)
                .unwrap();
        let trimmed =
            canonical_intent_message("device", "d1", "name", b"prod-db", 1, &n, 1_700_000_000)
                .unwrap();
        assert_eq!(
            untrimmed, trimmed,
            "Q12 fix: pre-canonicalization must make untrimmed input produce same bytes as trimmed"
        );
    }

    #[test]
    fn canonical_q12_nfc_matches_nfd_input() {
        let n = fresh_nonce();
        let nfc = canonical_intent_message(
            "device",
            "d1",
            "name",
            "café".as_bytes(),
            1,
            &n,
            1_700_000_000,
        )
        .unwrap();
        let nfd = canonical_intent_message(
            "device",
            "d1",
            "name",
            "cafe\u{0301}".as_bytes(),
            1,
            &n,
            1_700_000_000,
        )
        .unwrap();
        assert_eq!(nfc, nfd);
    }

    #[test]
    fn canonical_rejects_bad_idents() {
        let n = fresh_nonce();
        // Empty scope_id
        assert!(matches!(
            canonical_intent_message("device", "", "name", b"v", 1, &n, 1).unwrap_err(),
            RenameIntentError::BadScopeId(_)
        ));
        // Whitespace in scope
        assert!(matches!(
            canonical_intent_message("dev ice", "d1", "name", b"v", 1, &n, 1).unwrap_err(),
            RenameIntentError::BadScope(_)
        ));
        // Non-ASCII in field
        assert!(matches!(
            canonical_intent_message("device", "d1", "fïeld", b"v", 1, &n, 1).unwrap_err(),
            RenameIntentError::BadField(_)
        ));
    }

    #[test]
    fn canonical_rejects_empty_new_value_after_canonicalize() {
        let n = fresh_nonce();
        // Whitespace-only — trims to empty
        assert!(matches!(
            canonical_intent_message("device", "d1", "name", b"   ", 1, &n, 1).unwrap_err(),
            RenameIntentError::NewValueEmpty
        ));
    }

    #[test]
    fn canonical_rejects_bad_nonce_len() {
        let too_short = [0u8; 8];
        let too_long = [0u8; 32];
        assert!(matches!(
            canonical_intent_message("device", "d1", "name", b"v", 1, &too_short, 1).unwrap_err(),
            RenameIntentError::BadNonceLen(8)
        ));
        assert!(matches!(
            canonical_intent_message("device", "d1", "name", b"v", 1, &too_long, 1).unwrap_err(),
            RenameIntentError::BadNonceLen(32)
        ));
    }

    #[test]
    fn canonical_rejects_oversize_new_value() {
        let n = fresh_nonce();
        let big = vec![b'a'; MAX_NEW_VALUE_LEN + 1];
        assert!(matches!(
            canonical_intent_message("device", "d1", "name", &big, 1, &n, 1).unwrap_err(),
            RenameIntentError::NewValueTooLarge(_)
        ));
    }

    #[test]
    fn canonical_distinct_for_distinct_fields() {
        // Tampering any single input field must produce different output bytes.
        // This is the integrity argument for the layout: each field is bound.
        let n = fresh_nonce();
        let base =
            canonical_intent_message("device", "d1", "name", b"v", 1, &n, 1_700_000_000).unwrap();

        let mut variants = vec![
            canonical_intent_message("session", "d1", "name", b"v", 1, &n, 1_700_000_000).unwrap(),
            canonical_intent_message("device", "d2", "name", b"v", 1, &n, 1_700_000_000).unwrap(),
            canonical_intent_message("device", "d1", "label", b"v", 1, &n, 1_700_000_000).unwrap(),
            canonical_intent_message("device", "d1", "name", b"w", 1, &n, 1_700_000_000).unwrap(),
            canonical_intent_message("device", "d1", "name", b"v", 2, &n, 1_700_000_000).unwrap(),
            canonical_intent_message(
                "device",
                "d1",
                "name",
                b"v",
                1,
                &[0xab; NONCE_LEN],
                1_700_000_000,
            )
            .unwrap(),
            canonical_intent_message("device", "d1", "name", b"v", 1, &n, 1_700_000_001).unwrap(),
        ];
        variants.push(base.clone());
        let mut sorted = variants.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            variants.len(),
            "every field tamper must produce distinct canonical bytes"
        );
    }

    // ── sign_intent / verify_intent ─────────────────────────────────────────

    #[test]
    fn sign_then_verify_round_trips() {
        let sk = fresh_keypair();
        let n = fresh_nonce();
        let sig = sign_intent(
            &sk,
            "device",
            "d1",
            "name",
            b"prod-db",
            7,
            &n,
            1_700_000_000,
        )
        .unwrap();
        verify_intent(
            &sk.verifying_key(),
            "device",
            "d1",
            "name",
            b"prod-db",
            7,
            &n,
            1_700_000_000,
            &sig,
        )
        .unwrap();
    }

    #[test]
    fn verify_rejects_tampered_new_value() {
        let sk = fresh_keypair();
        let n = fresh_nonce();
        let sig = sign_intent(&sk, "device", "d1", "name", b"prod-db", 7, &n, 1).unwrap();
        let err = verify_intent(
            &sk.verifying_key(),
            "device",
            "d1",
            "name",
            b"hacked-db", // <- tampered
            7,
            &n,
            1,
            &sig,
        )
        .unwrap_err();
        assert!(matches!(err, RenameIntentError::BadSignature));
    }

    #[test]
    fn verify_rejects_wrong_pubkey() {
        let signer = fresh_keypair();
        let attacker = fresh_keypair();
        let n = fresh_nonce();
        let sig = sign_intent(&signer, "device", "d1", "name", b"v", 1, &n, 1).unwrap();
        let err = verify_intent(
            &attacker.verifying_key(),
            "device",
            "d1",
            "name",
            b"v",
            1,
            &n,
            1,
            &sig,
        )
        .unwrap_err();
        assert!(matches!(err, RenameIntentError::BadSignature));
    }

    #[test]
    fn verify_rejects_tampered_nonce() {
        let sk = fresh_keypair();
        let n = fresh_nonce();
        let sig = sign_intent(&sk, "device", "d1", "name", b"v", 1, &n, 1).unwrap();
        let mut bad = n;
        bad[0] ^= 1;
        let err = verify_intent(
            &sk.verifying_key(),
            "device",
            "d1",
            "name",
            b"v",
            1,
            &bad,
            1,
            &sig,
        )
        .unwrap_err();
        assert!(matches!(err, RenameIntentError::BadSignature));
    }

    #[test]
    fn verify_rejects_bad_signature_len() {
        let sk = fresh_keypair();
        let n = fresh_nonce();
        let _sig = sign_intent(&sk, "device", "d1", "name", b"v", 1, &n, 1).unwrap();
        let short = vec![0u8; 32];
        let err = verify_intent(
            &sk.verifying_key(),
            "device",
            "d1",
            "name",
            b"v",
            1,
            &n,
            1,
            &short,
        )
        .unwrap_err();
        assert!(matches!(err, RenameIntentError::BadSignatureLen(32)));
    }

    #[test]
    fn verify_q12_user_signs_untrimmed_omtc_signs_trimmed_both_verify() {
        // The Q12 invariant in action: browser signs the user-typed
        // "  prod-db  ", omtc receives and verifies passing the same string,
        // and the canonical_intent_message internal trim makes both sides
        // produce identical payload bytes. The signature is unconditionally
        // valid AND the "trusted" value (post-canonicalize) is "prod-db".
        let sk = fresh_keypair();
        let n = fresh_nonce();
        let sig = sign_intent(&sk, "device", "d1", "name", b"  prod-db  ", 1, &n, 1).unwrap();

        // omtc handler can pass the same untrimmed value:
        verify_intent(
            &sk.verifying_key(),
            "device",
            "d1",
            "name",
            b"  prod-db  ",
            1,
            &n,
            1,
            &sig,
        )
        .expect("untrimmed verify");

        // Or call canonicalize_new_value first and pass the trimmed form:
        let trimmed = canonicalize_new_value(b"  prod-db  ");
        verify_intent(
            &sk.verifying_key(),
            "device",
            "d1",
            "name",
            &trimmed,
            1,
            &n,
            1,
            &sig,
        )
        .expect("trimmed verify");

        // The post-canonicalize value is what omtc will pass to
        // signed_meta::canonical_payload as the SignedMetaEntry's value.
        assert_eq!(trimmed, b"prod-db");
    }

    // ── check_issued_at ─────────────────────────────────────────────────────

    #[test]
    fn issued_at_within_window_passes() {
        check_issued_at(1_700_000_000, 1_700_000_000).unwrap();
        check_issued_at(1_700_000_000, 1_700_000_000 + ISSUED_AT_SKEW_SECS).unwrap();
        check_issued_at(1_700_000_000, 1_700_000_000 - ISSUED_AT_SKEW_SECS).unwrap();
    }

    #[test]
    fn issued_at_too_old_rejected() {
        let err =
            check_issued_at(1_700_000_000, 1_700_000_000 + ISSUED_AT_SKEW_SECS + 1).unwrap_err();
        assert!(matches!(err, RenameIntentError::IssuedAtSkew { .. }));
    }

    #[test]
    fn issued_at_too_future_rejected() {
        let err =
            check_issued_at(1_700_000_000, 1_700_000_000 - ISSUED_AT_SKEW_SECS - 1).unwrap_err();
        assert!(matches!(err, RenameIntentError::IssuedAtSkew { .. }));
    }

    // ── check_scope_binding ─────────────────────────────────────────────────

    #[test]
    fn scope_binding_match() {
        check_scope_binding("device", "abc", "device", "abc").unwrap();
    }

    #[test]
    fn scope_binding_rejects_cross_device_attack() {
        // qwen Q9 angle: omts could try to apply a device-A intent to device-B.
        let err = check_scope_binding("device", "abc", "device", "xyz").unwrap_err();
        assert!(matches!(err, RenameIntentError::ScopeMismatch { .. }));
    }

    #[test]
    fn scope_binding_rejects_cross_scope_attack() {
        let err = check_scope_binding("device", "abc", "session", "abc").unwrap_err();
        assert!(matches!(err, RenameIntentError::ScopeMismatch { .. }));
    }
}
