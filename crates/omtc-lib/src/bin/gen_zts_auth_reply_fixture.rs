//! Regenerates the committed AUTH_REPLY fixture consumed by:
//!   - crates/omtc-lib/tests/zts_auth_reply_mitm.rs
//!   - web/src/js/__tests__/zts_auth_reply_mitm.test.js
//!
//! Run via `scripts/regen-zts-auth-reply-fixture.sh`. Outputs a single hex
//! line to stdout; the script redirects it to the fixture path.
//!
//! Deterministic inputs (fixed Ed25519 seeds) — but note the omtc ECDH
//! ephemeral is generated inside `handle_auth_request` via OsRng, so the
//! fixture is NOT byte-deterministic. That is fine: the fixture pins
//! *structure and reachability* (a real frame from the current code path
//! that both Rust and JS sides can decode and verify). The byte-exact
//! cross-stack vector lives in `crates/omt-common/src/proto.rs` tests.

use ed25519_dalek::SigningKey as EdSigningKey;
use omt_common::proto::{AuthBody, Header, MsgType, encode_frame};
use omtc_lib::auth::AuthHandler;
use omtc_lib::e2e_crypto::ReconnectTokenManager;
use omtc_lib::ssh_keys::AuthorizedKeysCache;
use prost::Message;
use ssh_key::PrivateKey;
use ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey, KeypairData};
use ssh_key::public::Ed25519PublicKey;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey};

const SESSION_ID: &str = "zts-auth-fixture-sid";

fn make_ed25519_privkey(seed: [u8; 32], comment: &str) -> PrivateKey {
    let signing = EdSigningKey::from_bytes(&seed);
    let keypair = Ed25519Keypair {
        public: Ed25519PublicKey(signing.verifying_key().to_bytes()),
        private: Ed25519PrivateKey::from_bytes(&seed),
    };
    PrivateKey::new(KeypairData::Ed25519(keypair), comment)
        .expect("constructing Ed25519 PrivateKey from fixed seed")
}

/// Ad-hoc tempdir: `std::env::temp_dir()/omt-fixture-<pid>-<nanos>`. Avoids
/// taking a runtime dep on `tempfile` (which is only a dev-dep here). The
/// directory is removed before exit.
fn make_temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("omt-fixture-{pid}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("create tempdir");
    dir
}

fn main() {
    // Deterministic identity keys (match Rust-side tests & zts_auth_reply_mitm.rs).
    let omtc_seed = [0x42u8; 32];
    let browser_seed = [0xBBu8; 32];

    let omtc_privkey = make_ed25519_privkey(omtc_seed, "omtc-identity");
    let browser_privkey = make_ed25519_privkey(browser_seed, "browser-identity");

    // authorized_keys — browser pubkey must be trusted by omtc.
    let tmp = make_temp_dir();
    let ak_path = tmp.join("authorized_keys");
    let browser_pubkey_ssh = browser_privkey
        .public_key()
        .to_openssh()
        .expect("encode browser pubkey as openssh");
    std::fs::write(&ak_path, format!("{browser_pubkey_ssh}\n")).expect("write authorized_keys");

    let ak_cache = Arc::new(Mutex::new(AuthorizedKeysCache::new(ak_path.clone())));
    let handler = AuthHandler::new(omtc_privkey, ak_cache);
    let mut mgr = ReconnectTokenManager::new(Duration::from_secs(300));

    // Browser ECDH (ephemeral) + sign the AUTH request.
    let browser_ecdh_secret = EphemeralSecret::random();
    let browser_ecdh_pub = X25519PublicKey::from(&browser_ecdh_secret);
    let browser_ecdh_bytes: [u8; 32] = *browser_ecdh_pub.as_bytes();

    let mut signed_data = Vec::new();
    signed_data.extend_from_slice(b"ed25519");
    signed_data.extend_from_slice(&browser_ecdh_bytes);
    signed_data.extend_from_slice(SESSION_ID.as_bytes());
    use ed25519_dalek::Signer;
    let browser_signing = EdSigningKey::from_bytes(&browser_seed);
    let browser_sig = browser_signing.sign(&signed_data).to_bytes().to_vec();

    // Drive the real code path.
    let result = handler
        .handle_auth_request(
            SESSION_ID,
            &browser_ecdh_bytes,
            "ed25519",
            &browser_pubkey_ssh,
            &browser_sig,
            &[],   // user_pubkey_raw — empty for legacy fixture
            &[],   // password_proof — ed25519 fixture (gitea#9)
            false, // register_key — ed25519 fixture (gitea#9)
            0,     // auth_issued_at — password-only field (gitea#9)
            &mut mgr,
        )
        .expect("handle_auth_request should succeed with deterministic inputs");

    // Build the AUTH_REPLY AuthBody exactly as holder.rs would wire it. The
    // fields populated here mirror the omtc → browser reply shape used on the
    // wire; unused fields (challenge, signature, sender_id) are left empty.
    let auth_body = AuthBody {
        pubkey: handler.pubkey_fingerprint(),
        ecdh_pub: result.reply_ecdh_pub.clone(),
        challenge: Vec::new(),
        signature: Vec::new(),
        reconnect_token: result.reconnect_token.to_vec(),
        sender_id: 0,
        ecdh_signature: result.ecdh_signature.to_vec(),
        key_confirm: omtc_lib::auth::compute_key_confirm(&result.session_key).to_vec(),
        ecdh_pub_echo: result.browser_ecdh_pub.clone(),
        pubkey_raw: handler.pubkey_raw(),
        user_pubkey_raw: Vec::new(), // omtc reply path; user pubkey is browser-originated only
        bootstrap_fingerprint: Vec::new(), // deterministic fixture has no bootstrap file
        pake_request: Vec::new(),    // browser → omtc only (gitea#25)
        pake_response: Vec::new(),   // omtc → browser KE2 only (gitea#25)
        pake_finish: Vec::new(),     // browser → omtc only (gitea#25)
        register_key: false,         // browser → omtc only (gitea#9)
        auth_issued_at: 0,           // browser → omtc only (gitea#9)
        identity_handshake: None,
    };
    let body_bytes = auth_body.encode_to_vec();

    let header = Header {
        sid: SESSION_ID.to_string(),
        r#type: MsgType::TypeAuth as i32,
        ..Default::default()
    };
    let frame = encode_frame(&header, &body_bytes).expect("encode_frame");

    // Emit a single hex line — the regen script redirects it to the fixture.
    println!("{}", hex::encode(frame));

    // Best-effort cleanup. We ignore errors — the OS will reap /tmp anyway.
    let _ = std::fs::remove_dir_all(&tmp);
}
