//! Integration test: the canonical_json bytes produced by
//! `omt_common::canonical_json` round-trip through an Ed25519 sign/verify.
//!
//! This is the SOLE Rust-side gate on Python↔Rust parity: if the signer
//! (Python / openssl) and the verifier (Rust / ed25519-dalek) ever disagree
//! on canonical bytes, every release signature breaks. The test signs a
//! manifest body, splices the signature inline, then verifies by stripping
//! `signature` back out — which must reproduce the original bytes exactly.
//!
//! Key material is irrelevant here — any 32-byte seed exercises the same
//! sign/verify path (real release keys live out of tree,
//! `~/.config/oh-my-term/secrets/`; never commit one for tests).

use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};
use omt_common::canonical_json::{canonicalize, canonicalize_without};

fn test_signing_key() -> SigningKey {
    // Arbitrary fixed seed — deterministic, not a real release key.
    let seed: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    SigningKey::from_bytes(&seed)
}

#[test]
fn sign_verify_roundtrip() {
    let key = test_signing_key();
    let pubkey = key.verifying_key();
    let manifest_body = serde_json::json!({
        "sha256": "abcd",
        "version": "3.26.0",
        "built_at": 1_776_869_703_i64,
        "next_pubkey": "APPxlw=",
        "next_pubkey_hash": "6d13",
    });
    // Sign the canonical bytes of the body (no signature field yet).
    let canonical = canonicalize(&manifest_body);
    let sig: Signature = key.sign(&canonical);
    let sig_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());

    // Now stitch the signature in, mirroring what sign-manifest.sh writes.
    let mut full = manifest_body.clone();
    full["signature"] = serde_json::Value::String(sig_b64);

    // Verifier strips `signature` back out and re-canonicalizes.
    let stripped = canonicalize_without(&full, "signature");
    assert_eq!(stripped, canonical, "stripping must round-trip exactly");

    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(full["signature"].as_str().unwrap())
        .unwrap();
    let sig_arr: [u8; 64] = sig_bytes.try_into().unwrap();
    let sig = Signature::from_bytes(&sig_arr);
    pubkey
        .verify(&stripped, &sig)
        .expect("signature over canonical bytes must verify");
}

#[test]
fn tamper_detection() {
    let key = test_signing_key();
    let pubkey = key.verifying_key();
    let body = serde_json::json!({"sha256":"good","version":"1"});
    let sig = key.sign(&canonicalize(&body));

    // Attacker flips sha256 AFTER signing, keeping the original signature.
    let mut full = body.clone();
    full["sha256"] = serde_json::Value::String("tampered".into());
    full["signature"] =
        serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()));

    let stripped = canonicalize_without(&full, "signature");
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(full["signature"].as_str().unwrap())
        .unwrap();
    let sig_arr: [u8; 64] = sig_bytes.try_into().unwrap();
    let sig = Signature::from_bytes(&sig_arr);
    assert!(
        pubkey.verify(&stripped, &sig).is_err(),
        "tampered sha256 must fail verification"
    );
}

#[test]
fn python_parity_fixed_vector() {
    // Guard against any drift in canonicalize() that would break the
    // Python signer. The expected bytes below are what
    //   json.dumps(d, separators=(',',':'), sort_keys=True, ensure_ascii=False)
    // produces in Python 3.x for the same input.
    let v = serde_json::json!({
        "built_at": 1_776_869_703_i64,
        "next_pubkey": "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=",
        "sha256": "0123abcd",
        "version": "3.26.0",
    });
    let got = canonicalize(&v);
    let expected = br#"{"built_at":1776869703,"next_pubkey":"APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=","sha256":"0123abcd","version":"3.26.0"}"#;
    assert_eq!(got.as_slice(), &expected[..]);
}
