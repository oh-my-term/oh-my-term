//! Integration test for `omtc_lib::verify_manifest` — the inline-
//! signature verifier used by the release-upgrade flow post-PR-4.
//!
//! Fixture `tests/fixtures/signed_manifest.json` was produced once by
//!     scripts/release/build-manifest.py + scripts/release/sign-manifest.sh
//! using the shared dev release key and is checked in. Regenerate with the
//! same two scripts (key out of tree: ~/.config/oh-my-term/secrets/
//! dev-release.key, gen-release-key.sh) if the canonical format or manifest
//! schema ever changes. The verifying pubkey below is the matching PUBLIC
//! half — public material, safe to inline.

use omtc_lib::verify_manifest;

fn pubkey_b64() -> String {
    // Public half of the shared dev release key (APPx…). Inline literal:
    // the private half never enters the repo.
    "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=".to_string()
}

fn signed_manifest() -> String {
    std::fs::read_to_string("tests/fixtures/signed_manifest.json").expect(
        "signed_manifest.json fixture missing — regenerate via scripts/release/sign-manifest.sh",
    )
}

#[test]
fn verify_good_signed_manifest() {
    let json = signed_manifest();
    let pk = pubkey_b64();
    verify_manifest(&json, &pk).expect("dev-keypair-signed fixture must verify");
}

#[test]
fn verify_tampered_manifest_fails() {
    // Flip one char in the version field. The signature was computed over
    // the original bytes, so the tampered manifest must fail verification.
    let json = signed_manifest().replace("\"version\":\"1.0.0\"", "\"version\":\"1.0.1\"");
    let pk = pubkey_b64();
    let err = verify_manifest(&json, &pk).expect_err("tampered manifest must not verify");
    // Don't hard-assert on a specific error variant — just that it rejected.
    let msg = format!("{err}");
    assert!(
        msg.contains("verification") || msg.contains("signature"),
        "unexpected error kind: {msg}"
    );
}

#[test]
fn verify_missing_signature_fails() {
    // Drop the signature field entirely.
    let mut v: serde_json::Value = serde_json::from_str(&signed_manifest()).unwrap();
    v.as_object_mut().unwrap().remove("signature");
    let json = serde_json::to_string(&v).unwrap();
    let pk = pubkey_b64();
    assert!(verify_manifest(&json, &pk).is_err());
}

#[test]
fn verify_bad_pubkey_fails() {
    let json = signed_manifest();
    // 32 random bytes, NOT the dev keypair — verification must reject.
    let bad_pk = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0u8; 32]);
    assert!(verify_manifest(&json, &bad_pk).is_err());
}
