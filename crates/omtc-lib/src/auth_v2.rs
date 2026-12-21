//! Device side of the confirmed terminal handshake.

use crate::auth::{AuthHandler, compute_key_confirm_with_label, derive_session_key_with_salt};
use crate::bootstrap_commit::{
    bootstrap_commit_path_for, bootstrap_fingerprint, read_bootstrap_commit,
    versioned_bootstrap_fingerprint,
};
use crate::e2e_crypto::{
    PendingIdentityOffer, PendingPasswordGrant, ReconnectTokenManager, SessionGrant,
};
use crate::ssh_keys::{KeyAuthorization, connection_key_fingerprint};
use omt_common::proto::v3::AuthBody;
use omt_common::{
    identity_handshake as hs,
    identity_signature::{IdentityPublicKey, IdentitySignatureAlgorithm},
};
use x25519_dalek::{EphemeralSecret, PublicKey};
use zeroize::Zeroizing;

fn offer_device_id_matches(offer_device_id: &str, device_id: &str, allow_direct_tofu: bool) -> bool {
    offer_device_id == device_id
        || (allow_direct_tofu && offer_device_id.starts_with("direct_"))
}

pub(crate) fn begin_password(
    sid: &str,
    device_id: &str,
    allow_direct_tofu: bool,
    request: &AuthBody,
    handler: &AuthHandler,
) -> Result<AuthBody, String> {
    reject_legacy_fields(request)?;
    let profile = request
        .identity_handshake
        .as_ref()
        .ok_or("missing identity handshake")?;
    hs::profile_bytes(profile, hs::PAKE_REQUEST).map_err(|e| e.to_string())?;
    let browser_algorithm = IdentitySignatureAlgorithm::from_wire(profile.browser_signature)
        .ok_or("unsupported browser signature algorithm")?;
    if !offer_device_id_matches(&profile.device_id, device_id, allow_direct_tofu)
        || profile.authorization != hs::PASSWORD
        || request.ecdh_pub.len() != 32
        || request.auth_issued_at == 0
        || !request.ecdh_pub_echo.is_empty()
        || !request.pake_finish.is_empty()
        || !request.signature.is_empty()
        || IdentityPublicKey::from_bytes(browser_algorithm, &request.pubkey_raw).is_none()
    {
        return Err("malformed terminal password request".into());
    }
    let device_key = handler.device_identity()?;
    let device_signature = device_key.algorithm().wire_id();
    if profile.device_signature != 0 && profile.device_signature != device_signature {
        return Err("the device identity does not match the requested signature algorithm".into());
    }
    let ke2 = handler
        .pake_begin(
            sid,
            &request.ecdh_pub,
            &request.pake_request,
            request.register_key,
            request.auth_issued_at,
            &request.pubkey_raw,
        )
        .map_err(|e| e.to_string())?;
    let mut profile = profile.clone();
    profile.flight = hs::PAKE_RESPONSE;
    profile.device_signature = device_signature;
    Ok(AuthBody {
        identity_handshake: Some(profile),
        pake_response: ke2,
        ecdh_pub_echo: request.ecdh_pub.clone(),
        pubkey_raw: device_key.to_bytes(),
        ..Default::default()
    })
}

pub(crate) fn begin(
    sid: &str,
    device_id: &str,
    allow_direct_tofu: bool,
    request: &AuthBody,
    handler: &AuthHandler,
    reconnects: &mut ReconnectTokenManager,
) -> Result<AuthBody, String> {
    let offer = request
        .identity_handshake
        .as_ref()
        .ok_or("missing identity handshake")?;
    reject_legacy_fields(request)?;
    if !offer_device_id_matches(&offer.device_id, device_id, allow_direct_tofu)
        || !request.ecdh_pub_echo.is_empty()
        || !request.pake_request.is_empty()
    {
        return Err("identity handshake is addressed to a different device".into());
    }
    let (message, browser_key) = hs::offer_message(sid, request).map_err(|e| e.to_string())?;
    if !browser_key.verify(&message, &request.signature) {
        return Err("browser signature verification failed".into());
    }
    let fingerprint = connection_key_fingerprint(&browser_key);
    let password = if offer.authorization == hs::PASSWORD {
        let record_digest = handler
            .verify_password_finish(
                sid,
                &request.ecdh_pub,
                &request.pake_finish,
                request.register_key,
                request.auth_issued_at,
                &request.pubkey_raw,
                &fingerprint,
            )
            .map_err(|e| e.to_string())?;
        Some(PendingPasswordGrant {
            record_digest,
            registration_proof: request.register_key.then(|| request.pake_finish.clone()),
        })
    } else {
        if handler.authorization_of_connection_fingerprint(&fingerprint) != KeyAuthorization::Listed
        {
            return Err(format!("browser key not in authorized_keys: {fingerprint}"));
        }
        None
    };

    let device_key = handler.device_identity()?;
    let algorithm = device_key.algorithm();
    if offer.device_signature != 0 && offer.device_signature != algorithm.wire_id() {
        return Err("the device identity does not match the requested signature algorithm".into());
    }
    let browser_ephemeral: [u8; 32] = request
        .ecdh_pub
        .as_slice()
        .try_into()
        .map_err(|_| "bad ephemeral key length")?;
    let ephemeral = EphemeralSecret::random();
    let ephemeral_public = PublicKey::from(&ephemeral);
    let shared = ephemeral.diffie_hellman(&PublicKey::from(browser_ephemeral));
    if !shared.was_contributory() {
        return Err("invalid browser X25519 key".into());
    }
    let transport = Zeroizing::new(
        derive_session_key_with_salt(shared.as_bytes(), sid, hs::KDF_SALT)
            .map_err(|e| e.to_string())?,
    );
    let pending = ReconnectTokenManager::prepare_reconnect(
        &transport,
        &browser_ephemeral,
        browser_key,
        SessionGrant::AuthorizedKeys,
        true,
    );
    let raw = device_key.to_bytes();
    let bootstrap = read_bootstrap_commit(&bootstrap_commit_path_for(algorithm))?
        .map(|commit| match &device_key {
            IdentityPublicKey::Ed25519(key) => {
                bootstrap_fingerprint(key.as_bytes(), &commit).to_vec()
            }
            IdentityPublicKey::EcdsaP384Sha384(_) => {
                versioned_bootstrap_fingerprint(algorithm, &raw, &commit).to_vec()
            }
        })
        .unwrap_or_default();

    let mut profile = offer.clone();
    profile.flight = hs::RESPONSE;
    profile.device_signature = algorithm.wire_id();
    let mut reply = AuthBody {
        pubkey: connection_key_fingerprint(&device_key).to_string(),
        pubkey_raw: raw,
        ecdh_pub: ephemeral_public.as_bytes().to_vec(),
        ecdh_pub_echo: browser_ephemeral.to_vec(),
        reconnect_token: pending.token().to_vec(),
        key_confirm: compute_key_confirm_with_label(&transport, hs::KEY_CONFIRM).to_vec(),
        bootstrap_fingerprint: bootstrap,
        identity_handshake: Some(profile.clone()),
        ..Default::default()
    };
    let transcript = hs::response_message(&message, offer, &reply).map_err(|e| e.to_string())?;
    reply.ecdh_signature = handler.sign_device_identity(&transcript)?;
    profile.flight = hs::CONFIRMATION;
    reconnects
        .stage_identity_offer(
            sid,
            browser_ephemeral,
            pending,
            hs::confirmation_message(&transcript),
            profile,
            password,
        )
        .map_err(|e| e.to_string())?;
    Ok(reply)
}

pub(crate) fn finish(
    sid: &str,
    request: &AuthBody,
    handler: &AuthHandler,
    reconnects: &mut ReconnectTokenManager,
) -> Result<PendingIdentityOffer, String> {
    reject_legacy_fields(request)?;
    let profile = request
        .identity_handshake
        .as_ref()
        .ok_or("missing identity handshake")?;
    let browser_ephemeral = request
        .ecdh_pub_echo
        .as_slice()
        .try_into()
        .map_err(|_| "bad confirmation ephemeral key")?;
    if !request.ecdh_pub.is_empty()
        || !request.pubkey_raw.is_empty()
        || !request.pake_request.is_empty()
        || !request.pake_finish.is_empty()
        || request.register_key
        || request.auth_issued_at != 0
    {
        return Err("unexpected key in terminal handshake confirmation".into());
    }
    let mut pending = reconnects
        .verify_identity_confirmation(sid, browser_ephemeral, profile, &request.signature)
        .map_err(|e| e.to_string())?;
    let fingerprint = connection_key_fingerprint(pending.reconnect.verifier());
    if let Some(password) = &pending.password {
        if !handler.password_record_matches(&password.record_digest) {
            return Err("device password changed during authentication".into());
        }
        if let Some(proof) = &password.registration_proof {
            use base64::Engine;
            let key = pending.reconnect.verifier();
            let algorithm = match key.algorithm() {
                IdentitySignatureAlgorithm::Ed25519 => "ssh-ed25519",
                IdentitySignatureAlgorithm::EcdsaP384Sha384 => "ecdsa-sha2-nistp384",
            };
            let wire = base64::engine::general_purpose::STANDARD.encode(key.openssh_blob());
            handler
                .register_password_key(&format!("{algorithm} {wire}"), &fingerprint, proof)
                .map_err(|e| e.to_string())?;
        }
        if handler.authorization_of_connection_fingerprint(&fingerprint) != KeyAuthorization::Listed
        {
            pending.reconnect.set_grant(SessionGrant::Password);
        }
    } else if handler.authorization_of_connection_fingerprint(&fingerprint)
        != KeyAuthorization::Listed
    {
        return Err(format!("browser key not in authorized_keys: {fingerprint}"));
    }
    Ok(pending)
}

fn reject_legacy_fields(body: &AuthBody) -> Result<(), String> {
    if !body.pubkey.is_empty()
        || !body.challenge.is_empty()
        || !body.user_pubkey_raw.is_empty()
        || !body.pake_response.is_empty()
        || !body.reconnect_token.is_empty()
        || body.sender_id != 0
        || !body.ecdh_signature.is_empty()
        || !body.key_confirm.is_empty()
        || !body.bootstrap_fingerprint.is_empty()
    {
        return Err("unexpected fields in terminal identity handshake".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use omt_common::proto::v3::TerminalIdentityHandshake;
    use ssh_key::{Algorithm, EcdsaCurve, PrivateKey};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const DEVICE: &str = "lab-device";
    const SESSION: &str = "terminal-session";

    #[test]
    fn confirmed_identity_requires_both_signers_and_current_authorization() {
        let p384 = Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP384,
        };
        for device_algorithm in [Algorithm::Ed25519, p384.clone()] {
            for browser_algorithm in [Algorithm::Ed25519, p384.clone()] {
                let device =
                    PrivateKey::random(&mut rand_core::OsRng, device_algorithm.clone()).unwrap();
                let browser = PrivateKey::random(&mut rand_core::OsRng, browser_algorithm).unwrap();
                let device_key = crate::identity::public_key(&device).unwrap();
                let browser_key = crate::identity::public_key(&browser).unwrap();
                let dir = tempfile::tempdir().unwrap();
                let ak = dir.path().join("authorized_keys");
                let ssh = browser.public_key().to_openssh().unwrap();
                std::fs::write(&ak, &ssh).unwrap();
                let cache = crate::ssh_keys::AuthorizedKeysCache::new(ak.clone());
                let handler = AuthHandler::new(device, Arc::new(Mutex::new(cache)));
                let mut manager = ReconnectTokenManager::new(Duration::from_secs(60));
                let ephemeral = EphemeralSecret::random();
                let offer = TerminalIdentityHandshake {
                    version: hs::VERSION,
                    flight: hs::OFFER,
                    browser_signature: browser_key.algorithm().wire_id(),
                    key_exchange: hs::X25519,
                    aead: hs::AES_256_GCM,
                    device_id: DEVICE.into(),
                    ..Default::default()
                };
                let mut request = AuthBody {
                    pubkey_raw: browser_key.to_bytes(),
                    ecdh_pub: PublicKey::from(&ephemeral).as_bytes().to_vec(),
                    identity_handshake: Some(offer.clone()),
                    ..Default::default()
                };
                let (offer_message, _) = hs::offer_message(SESSION, &request).unwrap();
                request.signature = crate::identity::sign(&browser, &offer_message).unwrap();
                let reply = begin(SESSION, DEVICE, false, &request, &handler, &mut manager).unwrap();
                let transcript = hs::response_message(&offer_message, &offer, &reply).unwrap();
                assert!(device_key.verify(&transcript, &reply.ecdh_signature));
                let mut altered = reply.clone();
                altered.reconnect_token[0] ^= 0x80;
                let altered = hs::response_message(&offer_message, &offer, &altered).unwrap();
                assert!(!device_key.verify(&altered, &reply.ecdh_signature));
                assert!(manager.token_fingerprint(SESSION).is_none());

                let mut profile = reply.identity_handshake.unwrap();
                profile.flight = hs::CONFIRMATION;
                let mut confirmation = AuthBody {
                    ecdh_pub_echo: request.ecdh_pub.clone(),
                    identity_handshake: Some(profile),
                    signature: request.signature.clone(),
                    ..Default::default()
                };
                assert!(finish(SESSION, &confirmation, &handler, &mut manager).is_err());
                confirmation.signature =
                    crate::identity::sign(&browser, &hs::confirmation_message(&transcript))
                        .unwrap();
                let pending = finish(SESSION, &confirmation, &handler, &mut manager).unwrap();
                manager.install_identity_offer(SESSION, pending).unwrap();
                assert!(manager.token_fingerprint(SESSION).is_some());
                assert!(finish(SESSION, &confirmation, &handler, &mut manager).is_err());

                let newer = begin(SESSION, DEVICE, false, &request, &handler, &mut manager).unwrap();
                let transcript = hs::response_message(&offer_message, &offer, &newer).unwrap();
                confirmation.signature =
                    crate::identity::sign(&browser, &hs::confirmation_message(&transcript))
                        .unwrap();
                std::fs::write(&ak, "# revoked\n").unwrap();
                assert!(finish(SESSION, &confirmation, &handler, &mut manager).is_err());
            }
        }
    }

    #[test]
    fn direct_tofu_device_id_only_accepted_on_direct_viewer_socket() {
        let device = PrivateKey::random(&mut rand_core::OsRng, Algorithm::Ed25519).unwrap();
        let browser = PrivateKey::random(&mut rand_core::OsRng, Algorithm::Ed25519).unwrap();
        let device_key = crate::identity::public_key(&device).unwrap();
        let browser_key = crate::identity::public_key(&browser).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ak = dir.path().join("authorized_keys");
        std::fs::write(&ak, browser.public_key().to_openssh().unwrap()).unwrap();
        let cache = crate::ssh_keys::AuthorizedKeysCache::new(ak);
        let handler = AuthHandler::new(device, Arc::new(Mutex::new(cache)));
        let mut manager = ReconnectTokenManager::new(Duration::from_secs(60));
        let ephemeral = EphemeralSecret::random();
        let offer = TerminalIdentityHandshake {
            version: hs::VERSION,
            flight: hs::OFFER,
            browser_signature: browser_key.algorithm().wire_id(),
            key_exchange: hs::X25519,
            aead: hs::AES_256_GCM,
            device_id: "direct_127_0_0_1_4222".into(),
            ..Default::default()
        };
        let mut request = AuthBody {
            pubkey_raw: browser_key.to_bytes(),
            ecdh_pub: PublicKey::from(&ephemeral).as_bytes().to_vec(),
            identity_handshake: Some(offer.clone()),
            ..Default::default()
        };
        let (offer_message, _) = hs::offer_message(SESSION, &request).unwrap();
        request.signature = crate::identity::sign(&browser, &offer_message).unwrap();

        // Relayed/server connections must still strictly reject foreign device_ids.
        let relayed_err = begin(SESSION, DEVICE, false, &request, &handler, &mut manager)
            .expect_err("relayed auth must reject direct_* TOFU device_id");
        assert!(relayed_err.contains("different device"));

        // Direct viewer connections accept direct_* TOFU offers and still bind the transcript.
        let reply = begin(SESSION, DEVICE, true, &request, &handler, &mut manager).unwrap();
        let transcript = hs::response_message(&offer_message, &offer, &reply).unwrap();
        assert!(device_key.verify(&transcript, &reply.ecdh_signature));
        let mut profile = reply.identity_handshake.unwrap();
        assert_eq!(profile.device_id, "direct_127_0_0_1_4222");
        profile.flight = hs::CONFIRMATION;
        let confirmation = AuthBody {
            ecdh_pub_echo: request.ecdh_pub.clone(),
            identity_handshake: Some(profile),
            signature: crate::identity::sign(&browser, &hs::confirmation_message(&transcript))
                .unwrap(),
            ..Default::default()
        };
        let pending = finish(SESSION, &confirmation, &handler, &mut manager).unwrap();
        manager.install_identity_offer(SESSION, pending).unwrap();
        assert!(manager.token_fingerprint(SESSION).is_some());
    }
}
