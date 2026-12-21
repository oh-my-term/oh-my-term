//! Inline-signature manifest verifier (PR 4 onward).
//!
//! Legacy flow (pre-PR-4): `{bin}.manifest.json` + `{bin}.manifest.json.sig`
//! as two files. The signature was raw 64 bytes.
//!
//! New flow (PR 4+): one file, `{bin}.manifest.json`, with a top-level
//! `signature` field whose value is the base64-encoded Ed25519 signature
//! over the canonical JSON of the manifest **without** the signature
//! field. Canonicalization matches `omt_common::canonical_json` (which
//! matches Python's `json.dumps(..., separators=(',',':'), sort_keys=True,
//! ensure_ascii=False).encode('utf-8')`).
//!
//! This module provides the Rust-side verifier. The signer lives in
//! `scripts/release/sign-manifest.sh`. The legacy `updater.rs::
//! verify_manifest_signature(body, sig, pubkey)` function remains for now
//! to service the two-URL self-update path; PR 5 will retire it alongside
//! versioned binary renames.

use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use omt_common::canonical_json::canonicalize_without;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("parse json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing signature field")]
    MissingSig,
    #[error("bad base64 signature")]
    B64Sig,
    #[error("bad signature length: expected 64 bytes, got {0}")]
    SigLen(usize),
    #[error("bad pubkey")]
    Pubkey,
    #[error("signature verification failed")]
    VerifyFailed,
}

/// Verify the inline Ed25519 signature on a manifest JSON blob against the
/// given base64-encoded 32-byte Ed25519 public key.
///
/// On success returns the parsed [`serde_json::Value`] (with the
/// `signature` field still present — callers who want the stripped body
/// can call [`omt_common::canonical_json::canonicalize_without`]
/// themselves).
pub fn verify_manifest(
    json_text: &str,
    pubkey_b64: &str,
) -> Result<serde_json::Value, VerifyError> {
    let v: serde_json::Value = serde_json::from_str(json_text)?;

    let sig_b64 = v
        .get("signature")
        .and_then(|x| x.as_str())
        .ok_or(VerifyError::MissingSig)?;
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_b64)
        .map_err(|_| VerifyError::B64Sig)?;
    let sig_len = sig_bytes.len();
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| VerifyError::SigLen(sig_len))?;
    let sig = Signature::from_bytes(&sig_arr);

    let pubkey_bytes = base64::engine::general_purpose::STANDARD
        .decode(pubkey_b64.trim())
        .map_err(|_| VerifyError::Pubkey)?;
    let pubkey_arr: [u8; 32] = pubkey_bytes.try_into().map_err(|_| VerifyError::Pubkey)?;
    let pubkey = VerifyingKey::from_bytes(&pubkey_arr).map_err(|_| VerifyError::Pubkey)?;

    let canonical = canonicalize_without(&v, "signature");
    // verify_strict (as the updater path already uses): rejects malleable
    // Ed25519 signature forms instead of accepting them (issue #182).
    pubkey
        .verify_strict(&canonical, &sig)
        .map_err(|_| VerifyError::VerifyFailed)?;

    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};
    use omt_common::canonical_json::canonicalize;

    fn make_signed(body: serde_json::Value, sk: &SigningKey) -> String {
        let canonical = canonicalize(&body);
        let sig = sk.sign(&canonical);
        let mut full = body;
        full["signature"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
        );
        serde_json::to_string(&full).unwrap()
    }

    #[test]
    fn ephemeral_key_roundtrip() {
        let sk = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let pk_b64 =
            base64::engine::general_purpose::STANDARD.encode(sk.verifying_key().to_bytes());
        let body = serde_json::json!({
            "sha256": "deadbeef", "version": "3.0.0", "built_at": 123_i64,
        });
        let signed = make_signed(body, &sk);
        verify_manifest(&signed, &pk_b64).unwrap();
    }

    #[test]
    fn rejects_wrong_key() {
        let sk = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let wrong_sk = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let wrong_pk_b64 =
            base64::engine::general_purpose::STANDARD.encode(wrong_sk.verifying_key().to_bytes());
        let body = serde_json::json!({"sha256":"x","version":"1"});
        let signed = make_signed(body, &sk);
        let err = verify_manifest(&signed, &wrong_pk_b64).unwrap_err();
        assert!(matches!(err, VerifyError::VerifyFailed));
    }

    #[test]
    fn rejects_invalid_pubkey_b64() {
        // Produce a real 64-byte signature so the flow reaches the pubkey
        // decode step (otherwise we'd short-circuit on B64Sig/SigLen).
        let sk = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let body = serde_json::json!({"sha256":"x","version":"1"});
        let signed = make_signed(body, &sk);
        let err = verify_manifest(&signed, "not!base64!").unwrap_err();
        assert!(matches!(err, VerifyError::Pubkey));
    }
}
