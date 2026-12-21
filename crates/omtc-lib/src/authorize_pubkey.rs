use omt_common::authorize_pubkey_intent::{canonical_authorize_pubkey_message, check_issued_at};
use omt_common::identity_signature::IdentityPublicKey;
use omt_common::proto::v3::{AuthorizePubkeyAckBody, AuthorizePubkeyRequestBody};
use std::path::Path;

pub mod status {
    pub const OK: u32 = 0;
    pub const VALIDATION_FAILED: u32 = 1;
    pub const MISSING_INTENT: u32 = 2;
    pub const UNAUTHORIZED_PUBKEY: u32 = 3;
    pub const INTENT_VERIFY_FAILED: u32 = 4;
}

fn err_ack(request_id: u64, status_code: u32, error: impl Into<String>) -> AuthorizePubkeyAckBody {
    AuthorizePubkeyAckBody {
        request_id,
        status: status_code,
        error: error.into(),
        already_present: false,
        fingerprint: String::new(),
        warning: String::new(),
    }
}

pub fn handle_authorize_pubkey_request(
    req: &AuthorizePubkeyRequestBody,
    self_device_id: &str,
    authorized_keys_path: &Path,
    now_ms: i64,
    intent_nonces: &crate::intent_nonce_cache::IntentNonceCache,
) -> AuthorizePubkeyAckBody {
    let Some(intent) = req.intent.as_ref() else {
        return err_ack(
            req.request_id,
            status::MISSING_INTENT,
            "authorize pubkey request missing intent",
        );
    };

    if intent.device_id != self_device_id {
        return err_ack(
            req.request_id,
            status::INTENT_VERIFY_FAILED,
            "intent device_id mismatch",
        );
    }
    if let Err(e) = check_issued_at(intent.issued_at, now_ms / 1000) {
        return err_ack(req.request_id, status::INTENT_VERIFY_FAILED, e.to_string());
    }
    let Some(verifying_key) = IdentityPublicKey::from_intent_bytes(&intent.user_pubkey) else {
        return err_ack(
            req.request_id,
            status::INTENT_VERIFY_FAILED,
            "invalid intent user public key",
        );
    };
    let message = match canonical_authorize_pubkey_message(
        &intent.device_id,
        &intent.target_pubkey,
        &intent.nonce,
        intent.issued_at,
    ) {
        Ok(message) => message,
        Err(e) => return err_ack(req.request_id, status::INTENT_VERIFY_FAILED, e.to_string()),
    };
    if !verifying_key.verify(&message, &intent.signature) {
        return err_ack(
            req.request_id,
            status::INTENT_VERIFY_FAILED,
            "intent signature verification failed",
        );
    }

    let mut authorized_keys =
        crate::ssh_keys::AuthorizedKeysCache::new(authorized_keys_path.to_path_buf());
    if !authorized_keys.check(&crate::ssh_keys::connection_key_fingerprint(&verifying_key)) {
        return err_ack(
            req.request_id,
            status::UNAUTHORIZED_PUBKEY,
            "intent.user_pubkey not in authorized_keys for this omtc",
        );
    }

    // Replay gate (4.2.32 audit F-1): the nonce is single-use inside the
    // issued_at window, so a captured "append public key" intent cannot be
    // replayed to re-add a key that was just removed. Recorded only after
    // every check has passed and immediately before the append — a request
    // rejected earlier (bad signature, unknown signer) must not consume
    // its nonce, or a relay could block a legitimate authorize by first
    // submitting a corrupted copy of the same intent.
    if !intent_nonces.check_and_record(
        &intent.nonce,
        now_ms / 1000,
        omt_common::authorize_pubkey_intent::ISSUED_AT_SKEW_SECS,
    ) {
        return err_ack(
            req.request_id,
            status::INTENT_VERIFY_FAILED,
            "intent nonce already used (replay)",
        );
    }

    match crate::ssh_keys::append_authorized_key(authorized_keys_path, &intent.target_pubkey) {
        Ok(outcome) => AuthorizePubkeyAckBody {
            request_id: req.request_id,
            status: status::OK,
            error: String::new(),
            already_present: outcome.already_present,
            fingerprint: outcome.fingerprint,
            warning: outcome.warning.unwrap_or_default(),
        },
        Err(e) => err_ack(req.request_id, status::VALIDATION_FAILED, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use omt_common::proto::v3::{AuthorizePubkeyIntentBody, AuthorizePubkeyRequestBody};
    use rand_core::OsRng;
    use ssh_key::{
        PrivateKey,
        private::{Ed25519Keypair, KeypairData},
    };
    use tempfile::TempDir;

    fn make_ssh_key() -> PrivateKey {
        PrivateKey::new(
            KeypairData::Ed25519(Ed25519Keypair::random(&mut OsRng)),
            "test",
        )
        .unwrap()
    }

    fn signed_req(
        request_id: u64,
        device_id: &str,
        target_pubkey: &str,
        signer: &SigningKey,
        issued_at: i64,
    ) -> AuthorizePubkeyRequestBody {
        let nonce = vec![4; 16];
        let sig = omt_common::authorize_pubkey_intent::sign_intent(
            signer,
            device_id,
            target_pubkey,
            &nonce,
            issued_at,
        )
        .unwrap();
        AuthorizePubkeyRequestBody {
            request_id,
            intent: Some(AuthorizePubkeyIntentBody {
                device_id: device_id.to_string(),
                target_pubkey: target_pubkey.to_string(),
                nonce,
                issued_at,
                user_pubkey: signer.verifying_key().to_bytes().to_vec(),
                signature: sig.to_vec(),
            }),
        }
    }

    #[test]
    fn accepts_authorized_initiator_and_appends_target() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let initiator = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let initiator_pub = ssh_key::PublicKey::new(
            ssh_key::public::KeyData::Ed25519(ssh_key::public::Ed25519PublicKey(
                initiator.verifying_key().to_bytes(),
            )),
            "initiator",
        )
        .to_openssh()
        .unwrap();
        std::fs::write(&ak, format!("{initiator_pub}\n")).unwrap();
        let target = make_ssh_key().public_key().to_openssh().unwrap();
        let req = signed_req(7, "dev-1", &target, &initiator, 1_778_140_633);

        let nonces = crate::intent_nonce_cache::IntentNonceCache::new();
        let ack = handle_authorize_pubkey_request(&req, "dev-1", &ak, 1_778_140_633_000, &nonces);

        assert_eq!(ack.status, status::OK);
        assert!(!ack.already_present);
        let written = std::fs::read_to_string(&ak).unwrap();
        assert!(written.contains("ssh-ed25519 "));
        // The target key's comment ("test") is carried through the intent and preserved
        // verbatim instead of being replaced by a synthesized origin tag.
        assert!(written.contains(" test"));
        assert!(!written.contains("omt-authorized"));
    }

    // 4.2.32 audit F-1: a captured authorize intent must not be replayable
    // inside the issued_at window (e.g. to re-append a key that was just
    // removed). The nonce cache turns the second submission into a reject
    // even though signature and issued_at are still valid.
    #[test]
    fn rejects_replayed_authorize_intent_within_window() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let initiator = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let initiator_pub = ssh_key::PublicKey::new(
            ssh_key::public::KeyData::Ed25519(ssh_key::public::Ed25519PublicKey(
                initiator.verifying_key().to_bytes(),
            )),
            "initiator",
        )
        .to_openssh()
        .unwrap();
        std::fs::write(&ak, format!("{initiator_pub}\n")).unwrap();
        let target = make_ssh_key().public_key().to_openssh().unwrap();
        let req = signed_req(11, "dev-1", &target, &initiator, 1_778_140_633);
        let nonces = crate::intent_nonce_cache::IntentNonceCache::new();

        let first = handle_authorize_pubkey_request(&req, "dev-1", &ak, 1_778_140_633_000, &nonces);
        assert_eq!(first.status, status::OK);
        // Simulate the admin removing the target key, then the attacker
        // replaying the identical (still-valid) intent.
        let written = std::fs::read_to_string(&ak)
            .unwrap()
            .lines()
            .filter(|l| !l.contains("ssh-ed25519 "))
            .map(|l| format!("{l}\n"))
            .collect::<String>();
        std::fs::write(&ak, format!("{initiator_pub}\n{written}")).unwrap();

        let replay =
            handle_authorize_pubkey_request(&req, "dev-1", &ak, 1_778_140_633_000, &nonces);
        assert_eq!(replay.status, status::INTENT_VERIFY_FAILED);
        assert!(replay.error.contains("replay"), "got: {}", replay.error);
        // And the removed key must NOT have been re-appended.
        let after = std::fs::read_to_string(&ak).unwrap();
        assert_eq!(after.matches("ssh-ed25519").count(), 1);
    }

    // 4.2.32 audit F-1 follow-up: the nonce is recorded only after all
    // checks pass, so a request rejected for a bad signature must NOT
    // consume its nonce — otherwise a relay could block a legitimate
    // authorize by first submitting a corrupted copy of the same intent.
    // signed_req() uses a fixed nonce, so the two requests share one.
    #[test]
    fn invalid_signature_does_not_consume_nonce() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let initiator = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let initiator_pub = ssh_key::PublicKey::new(
            ssh_key::public::KeyData::Ed25519(ssh_key::public::Ed25519PublicKey(
                initiator.verifying_key().to_bytes(),
            )),
            "initiator",
        )
        .to_openssh()
        .unwrap();
        std::fs::write(&ak, format!("{initiator_pub}\n")).unwrap();
        let target = make_ssh_key().public_key().to_openssh().unwrap();

        let mut corrupted = signed_req(13, "dev-1", &target, &initiator, 1_778_140_633);
        let sig = &mut corrupted.intent.as_mut().unwrap().signature;
        let last = sig.len() - 1;
        sig[last] ^= 1;

        let nonces = crate::intent_nonce_cache::IntentNonceCache::new();
        let first =
            handle_authorize_pubkey_request(&corrupted, "dev-1", &ak, 1_778_140_633_000, &nonces);
        assert_eq!(first.status, status::INTENT_VERIFY_FAILED);
        assert!(!first.error.contains("replay"), "got: {}", first.error);

        // The legitimate intent reusing that nonce still goes through.
        let legit = signed_req(14, "dev-1", &target, &initiator, 1_778_140_633);
        let second =
            handle_authorize_pubkey_request(&legit, "dev-1", &ak, 1_778_140_633_000, &nonces);
        assert_eq!(second.status, status::OK);
    }

    #[test]
    fn rejects_initiator_absent_from_authorized_keys() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let initiator = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let target = make_ssh_key().public_key().to_openssh().unwrap();
        let req = signed_req(8, "dev-1", &target, &initiator, 1_778_140_633);

        let nonces = crate::intent_nonce_cache::IntentNonceCache::new();
        let ack = handle_authorize_pubkey_request(&req, "dev-1", &ak, 1_778_140_633_000, &nonces);

        assert_eq!(ack.status, status::UNAUTHORIZED_PUBKEY);
    }

    #[test]
    fn rejects_wrong_device_id() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let initiator = {
            let b: [u8; 32] = rand::random();
            SigningKey::from_bytes(&b)
        };
        let target = make_ssh_key().public_key().to_openssh().unwrap();
        let req = signed_req(9, "other-dev", &target, &initiator, 1_778_140_633);

        let nonces = crate::intent_nonce_cache::IntentNonceCache::new();
        let ack = handle_authorize_pubkey_request(&req, "dev-1", &ak, 1_778_140_633_000, &nonces);

        assert_eq!(ack.status, status::INTENT_VERIFY_FAILED);
    }
}
