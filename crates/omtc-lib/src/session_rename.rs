//! Handler for omts → omtc `TypeSessionRenameRequest`. Mirrors `device_rename`
//! but signs `(scope=session, scope_id=<session_id>, field=name)` instead of
//! the per-device name entry.
//!
//! Issue #66 alignment: same grace-window contract as `device_rename` —
//! signed-intent path with `RenameIntentBody` is the post-fix flow; legacy
//! unsigned requests are accepted during the grace window with
//! `deprecated_unsigned = true` in the ack; after `enforce_intent` flips,
//! unsigned requests are rejected. See `crate::device_rename` module docs
//! for the full trust model.
//!
//! Design notes (pre-#66, retained):
//! - `scope_id` comes from the request body (`session_id`), NOT from the omtc's
//!   `self_device_id`. An omtc holds many sessions; the request must be explicit
//!   about which one to rename. omtc does NOT cross-check that `session_id`
//!   belongs to itself: omts is the authorization boundary (user-scoped lookup
//!   at POST /rename), and maintaining a local session_id set on omtc would
//!   duplicate state for no additional defense against a compromised omts —
//!   a compromised omts can relay arbitrary frames anyway.
//! - omts is the source-of-truth for `prior_rev`. omtc does not maintain a
//!   signed_meta cache — it just signs at `prior_rev + 1`. Concurrent-rename
//!   races are caught on the omts side by `handler_signed_meta::handle_put`
//!   rev-monotonicity enforcement.

use omt_common::identity_signature::IdentityPublicKey;
use omt_common::proto::v3::{RenameIntentBody, SessionRenameAckBody, SessionRenameRequestBody};
use omt_common::rename_intent::{
    canonical_intent_message, canonicalize_new_value, check_issued_at, check_scope_binding,
};
use omt_common::signed_meta::SignedMetaError;

use crate::signed_meta::{MetadataSigner, make_entry};
use crate::trusted_users::TrustedUserPubkeys;

mod status {
    pub const OK: u32 = 0;
    pub const VALIDATION_FAILED: u32 = 1;
    pub const MISSING_INTENT: u32 = 2;
    pub const UNAUTHORIZED_PUBKEY: u32 = 3;
    pub const INTENT_VERIFY_FAILED: u32 = 4;
}

#[allow(clippy::too_many_arguments)]
pub fn handle_session_rename_request(
    req: &SessionRenameRequestBody,
    sk: &impl MetadataSigner,
    signer_fp: &str,
    now_ms: i64,
    trusted_users: &TrustedUserPubkeys,
    intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
    enforce_intent: bool,
) -> SessionRenameAckBody {
    let now_secs = now_ms / 1000;
    match req.intent.as_ref() {
        Some(intent) => verify_and_sign_with_intent(
            req.request_id,
            intent,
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
            sign_legacy_unsigned(req, sk, signer_fp, now_ms)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_and_sign_with_intent(
    request_id: u64,
    intent: &RenameIntentBody,
    sk: &impl MetadataSigner,
    signer_fp: &str,
    now_ms: i64,
    now_secs: i64,
    trusted_users: &TrustedUserPubkeys,
    intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
) -> SessionRenameAckBody {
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
    if intent.scope_id.trim().is_empty() {
        return err_ack(
            request_id,
            status::VALIDATION_FAILED,
            "intent.scope_id (session id) is required",
        );
    }
    // Scope must be "session"; scope_id is the session id from the intent
    // (the legacy req.session_id is ignored when intent is present).
    if let Err(e) =
        check_scope_binding(&intent.scope, &intent.scope_id, "session", &intent.scope_id)
    {
        return err_ack(request_id, status::INTENT_VERIFY_FAILED, &format!("{e}"));
    }
    if intent.scope != "session" {
        return err_ack(
            request_id,
            status::INTENT_VERIFY_FAILED,
            &format!("intent.scope must be \"session\", got {:?}", intent.scope),
        );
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
        "session",
        &intent.scope_id,
        "name",
        &canonical_value,
        new_rev,
        now_ms,
    ) {
        Ok(entry) => SessionRenameAckBody {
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
    req: &SessionRenameRequestBody,
    sk: &impl MetadataSigner,
    signer_fp: &str,
    now_ms: i64,
) -> SessionRenameAckBody {
    if req.session_id.trim().is_empty() {
        return err_ack(
            req.request_id,
            status::VALIDATION_FAILED,
            "session id is required",
        );
    }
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
        "session",
        &req.session_id,
        "name",
        trimmed.as_bytes(),
        new_rev,
        now_ms,
    ) {
        Ok(entry) => SessionRenameAckBody {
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

fn err_ack(request_id: u64, status: u32, msg: &str) -> SessionRenameAckBody {
    SessionRenameAckBody {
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

    fn build_intent(
        user_sk: &SigningKey,
        sess_id: &str,
        new_value: &str,
        prior_rev: u64,
        issued_at: i64,
        nonce: &[u8],
    ) -> RenameIntentBody {
        let pubkey = user_sk.verifying_key().to_bytes().to_vec();
        let sig = sign_intent(
            user_sk,
            "session",
            sess_id,
            "name",
            new_value.as_bytes(),
            prior_rev,
            nonce,
            issued_at,
        )
        .expect("sign_intent");
        RenameIntentBody {
            scope: "session".into(),
            scope_id: sess_id.into(),
            field: "name".into(),
            new_value: new_value.into(),
            prior_rev,
            nonce: nonce.to_vec(),
            issued_at,
            user_pubkey: pubkey,
            signature: sig.to_vec(),
        }
    }

    // ── Legacy unsigned path ────────────────────────────────────────────────

    #[test]
    fn legacy_unsigned_grace_succeeds() {
        let (sk, fp) = sk_from(0x11);
        let req = SessionRenameRequestBody {
            request_id: 7,
            session_id: "sess-1".into(),
            new_name: "prod-db".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_session_rename_request(
            &req,
            &sk,
            &fp,
            100_000,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::OK);
        assert!(ack.deprecated_unsigned);
        let entry = ack.entry.unwrap();
        assert_eq!(entry.rev, 1);
        assert_eq!(entry.scope, "session");
        assert_eq!(entry.scope_id, "sess-1");
        assert_eq!(entry.value, b"prod-db");
        assert!(
            verify_entry(
                &sk.verifying_key(),
                &entry.scope,
                &entry.scope_id,
                &entry.field,
                &entry.value,
                entry.rev,
                entry.issued_at,
                &entry.sig,
            )
            .is_ok()
        );
    }

    #[test]
    fn legacy_unsigned_after_enforcement_rejected() {
        let (sk, fp) = sk_from(0x11);
        let req = SessionRenameRequestBody {
            request_id: 7,
            session_id: "sess-1".into(),
            new_name: "prod-db".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_session_rename_request(
            &req,
            &sk,
            &fp,
            100_000,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            true,
        );
        assert_eq!(ack.status, status::MISSING_INTENT);
    }

    #[test]
    fn legacy_empty_session_id_returns_validation_failed() {
        let (sk, fp) = sk_from(0x33);
        let req = SessionRenameRequestBody {
            request_id: 1,
            session_id: "".into(),
            new_name: "x".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_session_rename_request(
            &req,
            &sk,
            &fp,
            0,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::VALIDATION_FAILED);
        assert!(ack.error.contains("session id"));
    }

    #[test]
    fn legacy_empty_name_returns_validation_failed() {
        let (sk, fp) = sk_from(0x44);
        let req = SessionRenameRequestBody {
            request_id: 1,
            session_id: "sess-1".into(),
            new_name: "   ".into(),
            prior_rev: 0,
            intent: None,
        };
        let trusted = TrustedUserPubkeys::new();
        let ack = handle_session_rename_request(
            &req,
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
    fn signed_intent_happy_path_succeeds() {
        let (device_sk, device_fp) = sk_from(0x44);
        let user_sk = user_keypair(0x99);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x42);
        let intent = build_intent(&user_sk, "sess-x", "prod-db", 3, now_secs, &nonce);

        let req = SessionRenameRequestBody {
            request_id: 11,
            session_id: "ignored-when-intent-present".into(),
            new_name: "ignored-too".into(),
            prior_rev: 999,
            intent: Some(intent),
        };

        let ack = handle_session_rename_request(
            &req,
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::OK, "signed path failed: {}", ack.error);
        assert!(!ack.deprecated_unsigned);
        let entry = ack.entry.unwrap();
        assert_eq!(entry.rev, 4, "rev comes from intent.prior_rev (3) + 1");
        assert_eq!(entry.scope, "session");
        assert_eq!(
            entry.scope_id, "sess-x",
            "scope_id comes from intent, not legacy field"
        );
        assert_eq!(entry.value, b"prod-db");
    }

    #[test]
    fn signed_intent_q12_canonicalization() {
        let (device_sk, device_fp) = sk_from(0x55);
        let user_sk = user_keypair(0xaa);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x33);
        let intent = build_intent(&user_sk, "sess-y", "  prod-db  ", 0, now_secs, &nonce);

        let req = SessionRenameRequestBody {
            request_id: 12,
            session_id: String::new(),
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_session_rename_request(
            &req,
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::OK, "Q12 path failed: {}", ack.error);
        assert_eq!(ack.entry.unwrap().value, b"prod-db");
    }

    #[test]
    fn signed_intent_unauthorized_pubkey_rejected() {
        let (device_sk, device_fp) = sk_from(0x66);
        let user_sk = user_keypair(0xbb);
        let trusted = TrustedUserPubkeys::new(); // empty

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x77);
        let intent = build_intent(&user_sk, "sess-z", "name", 0, now_secs, &nonce);

        let req = SessionRenameRequestBody {
            request_id: 13,
            session_id: String::new(),
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_session_rename_request(
            &req,
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::UNAUTHORIZED_PUBKEY);
    }

    #[test]
    fn signed_intent_wrong_scope_rejected() {
        // device-scoped intent applied to session_rename handler.
        let (device_sk, device_fp) = sk_from(0x88);
        let user_sk = user_keypair(0xdd);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x99);
        let pubkey = user_sk.verifying_key().to_bytes().to_vec();
        let sig = sign_intent(
            &user_sk, "device", "dev-x", "name", b"v", 0, &nonce, now_secs,
        )
        .unwrap();
        let intent = RenameIntentBody {
            scope: "device".into(),
            scope_id: "dev-x".into(),
            field: "name".into(),
            new_value: "v".into(),
            prior_rev: 0,
            nonce: nonce.clone(),
            issued_at: now_secs,
            user_pubkey: pubkey,
            signature: sig.to_vec(),
        };

        let req = SessionRenameRequestBody {
            request_id: 15,
            session_id: String::new(),
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_session_rename_request(
            &req,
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
    fn signed_intent_tampered_value_rejected() {
        let (device_sk, device_fp) = sk_from(0x77);
        let user_sk = user_keypair(0xcc);
        let trusted = TrustedUserPubkeys::new();
        trusted.insert(user_sk.verifying_key().to_bytes());

        let now_ms = 1_700_000_000_000_i64;
        let now_secs = now_ms / 1000;
        let nonce = fixed_nonce(0x88);
        let mut intent = build_intent(&user_sk, "sess-q", "good", 0, now_secs, &nonce);
        intent.new_value = "evil".to_string();

        let req = SessionRenameRequestBody {
            request_id: 14,
            session_id: String::new(),
            new_name: String::new(),
            prior_rev: 0,
            intent: Some(intent),
        };
        let ack = handle_session_rename_request(
            &req,
            &device_sk,
            &device_fp,
            now_ms,
            &trusted,
            &crate::intent_nonce_cache::IntentNonceCache::new(),
            false,
        );
        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
    }
}
