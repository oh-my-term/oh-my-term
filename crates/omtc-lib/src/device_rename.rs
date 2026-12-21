//! Handler for omts → omtc `TypeDeviceRenameRequest`. The omtc produces a new
//! `(scope=device, scope_id=<self>, field=name)` entry at rev = prior_rev+1,
//! signed with the device's Ed25519 identity key, and returns it inside a
//! `TypeDeviceRenameAck`.
//!
//! Spec: (archived specs, see git history) §6 (item #10)
//! plus #66 (browser-signed rename intent) which adds the `intent` envelope
//! and `deprecated_unsigned` audit flag.
//!
//! Trust model post-#66:
//!
//! - **Signed path** (`req.intent` present): omtc verifies the Ed25519
//!   signature against the canonical bytes computed by the browser
//!   (`omt_common::rename_intent::verify_intent`), checks the embedded
//!   `user_pubkey` is in the per-process `TrustedUserPubkeys` registry
//!   (populated at TypeAuth time, phase 4), enforces `issued_at` skew
//!   bounds, and pins `(scope, scope_id)` to `(device, self_device_id)`.
//!   The signed `new_value` is the user-typed string AFTER NFC + trim
//!   (qwen Q12 fix) — the same bytes the browser computed before
//!   signing — so omtc never attests a value the user did not authorize.
//!
//! - **Legacy unsigned path** (`req.intent` absent): during the grace
//!   window, omtc accepts the legacy `req.new_name` + `req.prior_rev` and
//!   sets `deprecated_unsigned = true` in the ack so omts can surface the
//!   audit signal in the admin dashboard. After the grace window
//!   (controlled by the omts-side `enforce_rename_intent` feature flag,
//!   phase 6), omtc rejects unsigned requests with status=2 ("missing
//!   intent envelope").
//!
//! - **Authorized-but-unsigned-pubkey** (`req.intent` present, signature
//!   verifies, but `user_pubkey` is NOT in `TrustedUserPubkeys`): omtc
//!   rejects with status=3 ("user_pubkey not authorized for this device").
//!   This is the qwen Q9 angle — without the trusted-user gate, a
//!   compromised omts could craft an intent + matching attacker keypair
//!   and the verify_strict signature alone would pass.

use omt_common::identity_signature::IdentityPublicKey;
use omt_common::proto::v3::{DeviceRenameAckBody, DeviceRenameRequestBody, RenameIntentBody};
use omt_common::rename_intent::{
    canonical_intent_message, canonicalize_new_value, check_issued_at, check_scope_binding,
};
use omt_common::signed_meta::SignedMetaError;

use crate::signed_meta::{MetadataSigner, make_entry};
use crate::trusted_users::TrustedUserPubkeys;

/// Status codes returned in `DeviceRenameAckBody.status`. 0 = ok; non-zero
/// is described in the ack's `error` field. Numeric codes are part of the
/// wire contract.
mod status {
    pub const OK: u32 = 0;
    pub const VALIDATION_FAILED: u32 = 1;
    pub const MISSING_INTENT: u32 = 2; // post-grace-window only
    pub const UNAUTHORIZED_PUBKEY: u32 = 3;
    pub const INTENT_VERIFY_FAILED: u32 = 4;
}

#[allow(clippy::too_many_arguments)]
pub fn handle_device_rename_request(
    req: &DeviceRenameRequestBody,
    self_device_id: &str,
    sk: &impl MetadataSigner,
    signer_fp: &str,
    now_ms: i64,
    trusted_users: &TrustedUserPubkeys,
    intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
    enforce_intent: bool,
) -> DeviceRenameAckBody {
    let now_secs = now_ms / 1000;
    match req.intent.as_ref() {
        Some(intent) => verify_and_sign_with_intent(
            req.request_id,
            intent,
            self_device_id,
            sk,
            signer_fp,
            now_ms,
            now_secs,
            trusted_users,
            intent_nonces,
        ),
        None => {
            if enforce_intent {
                return err_ack(
                    req.request_id,
                    status::MISSING_INTENT,
                    "rename request missing intent envelope (#66 enforcement active)",
                );
            }
            sign_legacy_unsigned(req, self_device_id, sk, signer_fp, now_ms)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_and_sign_with_intent(
    request_id: u64,
    intent: &RenameIntentBody,
    self_device_id: &str,
    sk: &impl MetadataSigner,
    signer_fp: &str,
    now_ms: i64,
    now_secs: i64,
    trusted_users: &TrustedUserPubkeys,
    intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
) -> DeviceRenameAckBody {
    let Some(verifying_key) = IdentityPublicKey::from_intent_bytes(&intent.user_pubkey) else {
        return err_ack(
            request_id,
            status::INTENT_VERIFY_FAILED,
            "intent.user_pubkey length or encoding invalid",
        );
    };
    if !trusted_users.is_authorized(&intent.user_pubkey) {
        return err_ack(
            request_id,
            status::UNAUTHORIZED_PUBKEY,
            "intent.user_pubkey not in trusted-users registry for this omtc",
        );
    }

    if let Err(e) = check_issued_at(intent.issued_at, now_secs) {
        return err_ack(request_id, status::INTENT_VERIFY_FAILED, &format!("{e}"));
    }
    if let Err(e) = check_scope_binding(&intent.scope, &intent.scope_id, "device", self_device_id) {
        return err_ack(request_id, status::INTENT_VERIFY_FAILED, &format!("{e}"));
    }

    let message = match canonical_intent_message(
        &intent.scope,
        &intent.scope_id,
        &intent.field,
        intent.new_value.as_bytes(),
        intent.prior_rev,
        &intent.nonce,
        intent.issued_at,
    ) {
        Ok(message) => message,
        Err(e) => return err_ack(request_id, status::INTENT_VERIFY_FAILED, &e.to_string()),
    };
    if !verifying_key.verify(&message, &intent.signature) {
        return err_ack(
            request_id,
            status::INTENT_VERIFY_FAILED,
            "intent signature verification failed",
        );
    }

    // qwen Q12: omtc signs the SignedMetaEntry over the SAME canonicalized
    // bytes the browser signed. `verify_intent` internally re-canonicalizes
    // when computing the payload, so we mirror here for the entry value.
    let canonical_value = canonicalize_new_value(intent.new_value.as_bytes());
    if canonical_value.len() > 256 {
        return err_ack(
            request_id,
            status::VALIDATION_FAILED,
            "name too long (> 256 bytes)",
        );
    }
    // Issue #184 N5: reject verbatim replays inside the issued_at window.
    // Recorded only after every check has passed and immediately before
    // the signed entry is produced — a request rejected earlier (bad
    // signature, bad scope) must not consume its nonce, or a relay could
    // block a legitimate rename by first submitting a corrupted copy of
    // the same intent (4.2.32 audit F-1 ordering).
    if !intent_nonces.check_and_record(
        &intent.nonce,
        now_secs,
        omt_common::rename_intent::ISSUED_AT_SKEW_SECS,
    ) {
        return err_ack(
            request_id,
            status::INTENT_VERIFY_FAILED,
            "intent nonce already used (replay)",
        );
    }
    let new_rev = intent.prior_rev.saturating_add(1);

    match make_entry(
        sk,
        signer_fp,
        "device",
        self_device_id,
        "name",
        &canonical_value,
        new_rev,
        now_ms,
    ) {
        Ok(entry) => DeviceRenameAckBody {
            request_id,
            status: status::OK,
            error: String::new(),
            entry: Some(entry),
            deprecated_unsigned: false,
        },
        Err(e) => err_ack(
            request_id,
            status::VALIDATION_FAILED,
            &format!("sign failed: {e:?}"),
        ),
    }
}

fn sign_legacy_unsigned(
    req: &DeviceRenameRequestBody,
    self_device_id: &str,
    sk: &impl MetadataSigner,
    signer_fp: &str,
    now_ms: i64,
) -> DeviceRenameAckBody {
    let trimmed = req.new_name.trim();
    if trimmed.is_empty() {
        return err_ack(
            req.request_id,
            status::VALIDATION_FAILED,
            "name is required",
        );
    }
    if trimmed.len() > 256 {
        return err_ack(
            req.request_id,
            status::VALIDATION_FAILED,
            "name too long (> 256 bytes)",
        );
    }
    let new_rev = req.prior_rev.saturating_add(1);

    match make_entry(
        sk,
        signer_fp,
        "device",
        self_device_id,
        "name",
        trimmed.as_bytes(),
        new_rev,
        now_ms,
    ) {
        Ok(entry) => DeviceRenameAckBody {
            request_id: req.request_id,
            status: status::OK,
            error: String::new(),
            entry: Some(entry),
            deprecated_unsigned: true,
        },
        Err(SignedMetaError::BadIdentifier(e)) => err_ack(
            req.request_id,
            status::VALIDATION_FAILED,
            &format!("bad identifier: {e}"),
        ),
        Err(SignedMetaError::ValueTooLarge(n)) => err_ack(
            req.request_id,
            status::VALIDATION_FAILED,
            &format!("value too large: {n} bytes"),
        ),
        Err(e) => err_ack(
            req.request_id,
            status::VALIDATION_FAILED,
            &format!("sign failed: {e:?}"),
        ),
    }
}

fn err_ack(request_id: u64, status: u32, msg: &str) -> DeviceRenameAckBody {
    DeviceRenameAckBody {
        request_id,
        status,
        error: msg.to_string(),
        entry: None,
        deprecated_unsigned: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use omt_common::proto::v3::{DeviceRenameRequestBody, RenameIntentBody};
    use omt_common::rename_intent::{NONCE_LEN, sign_intent};
    use omt_common::signed_meta::verify_entry;

    fn sk_from(seed: u8) -> (SigningKey, String) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let fp = format!("SHA256:{:02x}", seed);
        (sk, fp)
    }

    fn user_keypair(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn fixed_nonce(byte: u8) -> Vec<u8> {
        vec![byte; NONCE_LEN]
    }

    /// Build a fully-signed RenameIntentBody for `(device, dev_id, name = new_value)`.
    fn build_intent(
        user_sk: &SigningKey,
        dev_id: &str,
        new_value: &str,
        prior_rev: u64,
        issued_at: i64,
        nonce: &[u8],
    ) -> RenameIntentBody {
        let pubkey = user_sk.verifying_key().to_bytes().to_vec();
        let sig = sign_intent(
            user_sk,
            "device",
            dev_id,
            "name",
            new_value.as_bytes(),
            prior_rev,
            nonce,
            issued_at,
        )
        .expect("sign_intent");
        RenameIntentBody {
            scope: "device".into(),
            scope_id: dev_id.into(),
            field: "name".into(),
            new_value: new_value.into(),
            prior_rev,
            nonce: nonce.to_vec(),
            issued_at,
            user_pubkey: pubkey,
            signature: sig.to_vec(),
        }
    }

    // ── Legacy unsigned path (during grace window, enforce=false) ───────────

    #[test]
    fn legacy_unsigned_grace_succeeds_with_deprecated_flag() {
        let (sk, fp) = sk_from(0x11);
        let req = DeviceRenameRequestBody {
            request_id: 7,
            new_name: "laptop".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_device_rename_request(
            &req,
            "dev-1",
            &sk,
            &fp,
            100_000,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::OK);
        assert!(
            ack.deprecated_unsigned,
            "legacy path must flag deprecated_unsigned"
        );
        let entry = ack.entry.unwrap();
        assert_eq!(entry.rev, 1);
        assert_eq!(entry.value, b"laptop");
    }

    #[test]
    fn legacy_unsigned_after_enforcement_rejected() {
        let (sk, fp) = sk_from(0x11);
        let req = DeviceRenameRequestBody {
            request_id: 7,
            new_name: "laptop".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_device_rename_request(
            &req,
            "dev-1",
            &sk,
            &fp,
            100_000,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            true,
        );
        assert_eq!(ack.status, status::MISSING_INTENT);
        assert!(ack.entry.is_none());
        assert!(ack.error.contains("missing intent"));
    }

    #[test]
    fn legacy_empty_name_returns_validation_failed() {
        let (sk, fp) = sk_from(0x33);
        let req = DeviceRenameRequestBody {
            request_id: 1,
            new_name: "   ".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_device_rename_request(
            &req,
            "dev-1",
            &sk,
            &fp,
            0,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::VALIDATION_FAILED);
        assert!(ack.error.contains("required"));
    }

    // ── Signed-intent path ──────────────────────────────────────────────────

    #[test]
    fn signed_intent_happy_path_succeeds_no_deprecated_flag() {
        let (device_sk, device_fp) = sk_from(0x44);
        let user_sk = user_keypair(0x99);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64; // 2023-11-14T22:13:20Z, ms
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x42);
        let intent = build_intent(&user_sk, "dev-1", "prod-db", 3, now_secs, &nonce);

        let req = DeviceRenameRequestBody {
            request_id: 11,
            new_name: "ignored-when-intent-present".into(),
            prior_rev: 999,
            intent: Some(intent),
        };

        let ack = handle_device_rename_request(
            &req,
            "dev-1",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(
            ack.status,
            status::OK,
            "signed path must succeed: {}",
            ack.error
        );
        assert!(!ack.deprecated_unsigned);
        let entry = ack.entry.unwrap();
        // qwen Q12: rev comes from intent.prior_rev (3 + 1 = 4), NOT req.prior_rev (999).
        assert_eq!(entry.rev, 4, "rev must come from intent, not legacy field");
        // qwen Q12: value is canonicalized (already canonical here, no trim/NFC needed).
        assert_eq!(entry.value, b"prod-db");
        assert!(
            verify_entry(
                &device_sk.verifying_key(),
                &entry.scope,
                &entry.scope_id,
                &entry.field,
                &entry.value,
                entry.rev,
                entry.issued_at,
                &entry.sig
            )
            .is_ok()
        );
    }

    #[test]
    fn signed_intent_q12_user_typed_untrimmed_omtc_signs_canonical() {
        // The qwen Q12 invariant: user types "  prod-db  ", browser signs
        // canonical (trimmed) form, omtc verifies + signs SignedMetaEntry
        // with the trimmed value. End-to-end the user's intent is preserved
        // and omtc never attests "  prod-db  " vs "prod-db" mismatch.
        let (device_sk, device_fp) = sk_from(0x55);
        let user_sk = user_keypair(0xaa);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x33);

        // Browser signs the user-typed (untrimmed) value. canonical_intent_message
        // internally canonicalizes, so signature is over the trimmed bytes.
        let intent = build_intent(&user_sk, "dev-2", "  prod-db  ", 0, now_secs, &nonce);
        let req = DeviceRenameRequestBody {
            request_id: 12,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };

        let ack = handle_device_rename_request(
            &req,
            "dev-2",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(
            ack.status,
            status::OK,
            "signed path must succeed: {}",
            ack.error
        );
        let entry = ack.entry.unwrap();
        // omtc attests the canonicalized form.
        assert_eq!(
            entry.value, b"prod-db",
            "Q12: omtc signs canonical bytes, not raw user input"
        );
    }

    #[test]
    fn signed_intent_unauthorized_pubkey_rejected() {
        let (device_sk, device_fp) = sk_from(0x66);
        let user_sk = user_keypair(0xbb);
        // Trusted set is EMPTY — pubkey not authorized.
        let trusted = TrustedUserPubkeys::new();

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x77);
        let intent = build_intent(&user_sk, "dev-3", "name", 0, now_secs, &nonce);

        let req = DeviceRenameRequestBody {
            request_id: 13,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_device_rename_request(
            &req,
            "dev-3",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::UNAUTHORIZED_PUBKEY);
        assert!(ack.entry.is_none());
        assert!(ack.error.contains("trusted-users"));
    }

    #[test]
    fn signed_intent_tampered_signature_rejected() {
        let (device_sk, device_fp) = sk_from(0x77);
        let user_sk = user_keypair(0xcc);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x88);
        let mut intent = build_intent(&user_sk, "dev-4", "good", 0, now_secs, &nonce);
        // Tamper the signed value while leaving signature intact.
        intent.new_value = "evil".to_string();

        let req = DeviceRenameRequestBody {
            request_id: 14,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_device_rename_request(
            &req,
            "dev-4",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
    }

    #[test]
    fn signed_intent_wrong_scope_rejected() {
        // qwen Q9 angle — omts forwards a session-scoped intent to the
        // device-rename handler.
        let (device_sk, device_fp) = sk_from(0x88);
        let user_sk = user_keypair(0xdd);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x99);
        // Build a session-scoped intent and try to apply it to a device.
        let pubkey = user_sk.verifying_key().to_bytes().to_vec();
        let sig = sign_intent(
            &user_sk, "session", "sess-x", "name", b"v", 0, &nonce, now_secs,
        )
        .unwrap();
        let intent = RenameIntentBody {
            scope: "session".into(),
            scope_id: "sess-x".into(),
            field: "name".into(),
            new_value: "v".into(),
            prior_rev: 0,
            nonce: nonce.clone(),
            issued_at: now_secs,
            user_pubkey: pubkey,
            signature: sig.to_vec(),
        };

        let req = DeviceRenameRequestBody {
            request_id: 15,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_device_rename_request(
            &req,
            "dev-5",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
        assert!(ack.error.contains("scope"));
    }

    #[test]
    fn signed_intent_cross_device_rejected() {
        // omts could try: take a legit intent for device-A and route it as
        // a TypeDeviceRenameRequest to device-B.
        let (device_sk, device_fp) = sk_from(0x10);
        let user_sk = user_keypair(0x20);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0xaa);
        let intent = build_intent(&user_sk, "dev-A", "v", 0, now_secs, &nonce);

        // Apply this device-A intent to omtc serving device-B.
        let req = DeviceRenameRequestBody {
            request_id: 16,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_device_rename_request(
            &req,
            "dev-B",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
        assert!(ack.error.contains("scope"));
    }

    #[test]
    fn signed_intent_expired_issued_at_rejected() {
        let (device_sk, device_fp) = sk_from(0x30);
        let user_sk = user_keypair(0x40);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0xbb);
        // Issued 1 hour in the past — well outside the 5-minute skew window.
        let intent = build_intent(&user_sk, "dev-6", "v", 0, now_secs - 3600, &nonce);

        let req = DeviceRenameRequestBody {
            request_id: 17,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_device_rename_request(
            &req,
            "dev-6",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
        assert!(ack.error.contains("skew") || ack.error.contains("issued"));
    }

    #[test]
    fn signed_intent_bad_pubkey_length_rejected() {
        let (device_sk, device_fp) = sk_from(0x50);
        let user_sk = user_keypair(0x60);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0xcc);
        let mut intent = build_intent(&user_sk, "dev-7", "v", 0, now_secs, &nonce);
        intent.user_pubkey = vec![0u8; 16]; // wrong length

        let req = DeviceRenameRequestBody {
            request_id: 18,
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_device_rename_request(
            &req,
            "dev-7",
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
    }

    #[test]
    fn ack_body_round_trips_through_terminal_msg_encoding() {
        // Pin that `terminal_msg_to_parts` / `frame_parts_to_terminal_msg`
        // base64-preserve the encoded `DeviceRenameAckBody` (including the
        // new `deprecated_unsigned` field).
        use base64::Engine;
        use omt_common::message::TerminalMessage;
        use omt_common::proto::{MsgType, frame_to_terminal_msg, terminal_msg_to_frame};
        use prost::Message;

        let (sk, fp) = sk_from(0x77);
        let req = DeviceRenameRequestBody {
            request_id: 42,
            new_name: "workstation".into(),
            prior_rev: 3,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_device_rename_request(
            &req,
            "dev-7",
            &sk,
            &fp,
            1_234_000,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert!(ack.deprecated_unsigned, "legacy path must set the flag");

        let encoded = ack.encode_to_vec();
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(&encoded);

        let msg = TerminalMessage {
            msg_type: "device_rename_ack".to_string(),
            session_id: String::new(),
            data: data_b64,
            ..Default::default()
        };
        let frame = terminal_msg_to_frame(&msg).expect("encode frame");
        let decoded = frame_to_terminal_msg(&frame).expect("decode frame");
        assert_eq!(decoded.msg_type, "device_rename_ack");

        let body_bytes = base64::engine::general_purpose::STANDARD
            .decode(&decoded.data)
            .expect("base64 decode");
        let decoded_ack = DeviceRenameAckBody::decode(&*body_bytes).expect("decode ack");
        assert_eq!(decoded_ack.request_id, 42);
        assert_eq!(decoded_ack.status, 0);
        assert!(decoded_ack.deprecated_unsigned);
        let entry = decoded_ack.entry.expect("entry present");
        assert_eq!(entry.rev, 4);
        assert_eq!(entry.value, b"workstation");

        let (hdr, _body) = omt_common::proto::decode_frame(&frame).unwrap();
        assert_eq!(hdr.r#type, MsgType::TypeDeviceRenameAck as i32);
    }
}
