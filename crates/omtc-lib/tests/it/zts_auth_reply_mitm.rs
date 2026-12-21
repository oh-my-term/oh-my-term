//! Paired regression tests for AUTH_REPLY ecdh_signature MITM resistance.
//! Closes issue #53.
//!
//! Spec: (archived specs, see git history) §5.4.
//! The JS mirror lives in web/src/js/__tests__/zts_auth_reply_mitm.test.js
//! and shares the hex fixture at web/src/js/__tests__/fixtures/zts_auth_reply_valid.hex
//! (regenerated via scripts/regen-zts-auth-reply-fixture.sh, which runs the
//! `gen_zts_auth_reply_fixture` bin under this crate).

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use omtc_lib::auth::AuthHandler;
use omtc_lib::e2e_crypto::ReconnectTokenManager;
use omtc_lib::ssh_keys::AuthorizedKeysCache;
use omt_common::proto::{AuthBody, MsgType, canonical_auth_reply_message, decode_frame};
use prost::Message;
use ssh_key::PrivateKey;
use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData};
use ssh_key::public::Ed25519PublicKey;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};

/// Identity seeds shared with `gen_zts_auth_reply_fixture` and auth.rs tests.
const OMTC_SEED: [u8; 32] = [0x42u8; 32];
const BROWSER_SEED: [u8; 32] = [0xBBu8; 32];

struct HarnessRun {
    sid: String,
    browser_ecdh: [u8; 32],
    omtc_ecdh: [u8; 32],
    reconnect_token: [u8; 32],
    ecdh_signature: [u8; 64],
}

fn make_ed25519_privkey(seed: [u8; 32], comment: &str) -> PrivateKey {
    let signing = SigningKey::from_bytes(&seed);
    let keypair = Ed25519Keypair {
        public: Ed25519PublicKey(signing.verifying_key().to_bytes()),
        private: Ed25519PrivateKey::from_bytes(&seed),
    };
    PrivateKey::new(KeypairData::Ed25519(keypair), comment)
        .expect("construct Ed25519 PrivateKey from seed")
}

fn omtc_verifying_key() -> VerifyingKey {
    SigningKey::from_bytes(&OMTC_SEED).verifying_key()
}

fn run_happy_auth(sid: &str) -> HarnessRun {
    let tmp = TempDir::new().unwrap();
    let ak_path: PathBuf = tmp.path().join("authorized_keys");

    let omtc_privkey = make_ed25519_privkey(OMTC_SEED, "omtc-identity");
    let browser_privkey = make_ed25519_privkey(BROWSER_SEED, "browser-identity");

    let browser_pubkey_ssh = browser_privkey.public_key().to_openssh().unwrap();
    std::fs::write(&ak_path, format!("{browser_pubkey_ssh}\n")).unwrap();

    let ak_cache = Arc::new(Mutex::new(AuthorizedKeysCache::new(ak_path)));
    let handler = AuthHandler::new(omtc_privkey, ak_cache);
    let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));

    let browser_ecdh_secret = EphemeralSecret::random();
    let browser_ecdh_pub = X25519PublicKey::from(&browser_ecdh_secret);
    let browser_ecdh: [u8; 32] = *browser_ecdh_pub.as_bytes();

    let mut signed_data = Vec::new();
    signed_data.extend_from_slice(b"ed25519");
    signed_data.extend_from_slice(&browser_ecdh);
    signed_data.extend_from_slice(sid.as_bytes());
    let browser_signing = SigningKey::from_bytes(&BROWSER_SEED);
    let browser_sig = browser_signing.sign(&signed_data).to_bytes().to_vec();

    let result = handler
        .handle_auth_request(
            sid,
            &browser_ecdh,
            "ed25519",
            &browser_pubkey_ssh,
            &browser_sig,
            &[], // user_pubkey_raw — empty for legacy MITM test
            &[],   // password_proof — legacy tests don't use password auth
            false, // register_key
            0,     // auth_issued_at
            &mut mgr,
        )
        .expect("happy-path AUTH should succeed");

    let omtc_ecdh: [u8; 32] = result.reply_ecdh_pub.as_slice().try_into().unwrap();

    HarnessRun {
        sid: sid.to_string(),
        browser_ecdh,
        omtc_ecdh,
        reconnect_token: result.reconnect_token,
        ecdh_signature: result.ecdh_signature,
    }
}

fn canonical_for(run: &HarnessRun) -> Vec<u8> {
    canonical_auth_reply_message(
        &run.sid,
        &run.browser_ecdh,
        &run.omtc_ecdh,
        &run.reconnect_token,
    )
    .expect("canonical message")
}

#[test]
fn valid_reply_verifies() {
    // Baseline: a freshly-produced reply verifies under the omtc identity key.
    let run = run_happy_auth("zts-mitm-valid");
    let msg = canonical_for(&run);
    let sig = Signature::from_bytes(&run.ecdh_signature);
    let vk = omtc_verifying_key();
    vk.verify(&msg, &sig)
        .expect("valid ecdh_signature must verify against canonical M");
}

#[test]
fn tamper_ecdh_pub_fails() {
    // Flip one byte of omtc's ecdh_pub inside M; signature must not verify.
    let run = run_happy_auth("zts-mitm-tamper-ecdh");
    let mut tampered_omtc = run.omtc_ecdh;
    tampered_omtc[0] ^= 0x01;

    let m_prime = canonical_auth_reply_message(
        &run.sid,
        &run.browser_ecdh,
        &tampered_omtc,
        &run.reconnect_token,
    )
    .unwrap();
    let sig = Signature::from_bytes(&run.ecdh_signature);
    assert!(
        omtc_verifying_key().verify(&m_prime, &sig).is_err(),
        "signature must not verify after flipping a byte in omtc ecdh_pub"
    );
}

#[test]
fn tamper_reconnect_token_fails() {
    // Pins qwen plan review M2: AUTH_REPLY reconnect_token MUST be covered by
    // the identity signature. Flipping any byte of the token must break verify.
    let run = run_happy_auth("zts-mitm-tamper-rtok");
    let mut tampered_token = run.reconnect_token;
    tampered_token[0] ^= 0x01;

    let m_prime =
        canonical_auth_reply_message(&run.sid, &run.browser_ecdh, &run.omtc_ecdh, &tampered_token)
            .unwrap();
    let sig = Signature::from_bytes(&run.ecdh_signature);
    assert!(
        omtc_verifying_key().verify(&m_prime, &sig).is_err(),
        "signature must not verify after flipping a byte in reconnect_token"
    );
}

#[test]
fn omtc_produces_nonempty_signature() {
    // Pins the #53 fix's omtc-side responsibility: AuthHandler::handle_auth_request
    // MUST populate ecdh_signature with 64 bytes on every non-bootstrap reply.
    // Regression gate for anyone who re-hardcodes Vec::new() like the pre-fix bug.
    let run = run_happy_auth("zts-mitm-nonempty-sig");
    assert_eq!(
        run.ecdh_signature.len(),
        64,
        "AUTH_REPLY ecdh_signature must be exactly 64 bytes, got {}",
        run.ecdh_signature.len(),
    );
    assert!(
        run.ecdh_signature.iter().any(|&b| b != 0),
        "ecdh_signature must not be all-zero"
    );
}

#[test]
fn wrong_pubkey_raw_fails() {
    // Verifying under an Ed25519 key that is NOT the omtc identity must fail,
    // even when the canonical message is bit-exact.
    let run = run_happy_auth("zts-mitm-wrong-key");
    let msg = canonical_for(&run);
    let sig = Signature::from_bytes(&run.ecdh_signature);
    let wrong_vk = SigningKey::from_bytes(&[0x43u8; 32]).verifying_key();
    assert!(
        wrong_vk.verify(&msg, &sig).is_err(),
        "signature must not verify under a non-identity Ed25519 key"
    );
}

#[test]
fn fixture_matches_current_code_path() {
    // Read the committed hex fixture (produced by `gen_zts_auth_reply_fixture`)
    // and assert it is still a well-formed AuthBody under the current code
    // path. If a proto field is renumbered or removed this will fail with:
    //     "regenerate via scripts/regen-zts-auth-reply-fixture.sh".
    // Repo split v2: the vector lives in this crate's fixtures (shared with
    // the JS-side MITM test) — no dependency on files outside the crate.
    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/zts_auth_reply_valid.hex");
    let hex_str = std::fs::read_to_string(&fixture_path)
        .unwrap_or_else(|e| panic!("read fixture {fixture_path:?}: {e}"))
        .trim()
        .to_string();
    let frame =
        hex::decode(&hex_str).expect("regenerate via scripts/regen-zts-auth-reply-fixture.sh");

    let (header, body) =
        decode_frame(&frame).expect("regenerate via scripts/regen-zts-auth-reply-fixture.sh");
    assert_eq!(
        header.r#type,
        MsgType::TypeAuth as i32,
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );

    let auth =
        AuthBody::decode(body).expect("regenerate via scripts/regen-zts-auth-reply-fixture.sh");
    assert_eq!(
        auth.ecdh_pub.len(),
        32,
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );
    assert!(
        !auth.ecdh_signature.is_empty(),
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );
    assert_eq!(
        auth.ecdh_signature.len(),
        64,
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );
    assert_eq!(
        auth.pubkey_raw.len(),
        32,
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );
    assert_eq!(
        auth.reconnect_token.len(),
        32,
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );
    assert_eq!(
        auth.ecdh_pub_echo.len(),
        32,
        "regenerate via scripts/regen-zts-auth-reply-fixture.sh"
    );
}
