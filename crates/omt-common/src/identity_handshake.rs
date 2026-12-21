//! Canonical messages for the confirmed terminal connection handshake.
//!
//! Protobuf is the envelope. Signatures cover the byte sequences below so a
//! relay cannot alter the suite, identities, target, ephemeral keys or token.

use crate::identity_signature::{IdentityPublicKey, IdentitySignatureAlgorithm};
use crate::proto::v3::{AuthBody, TerminalIdentityHandshake};

pub const VERSION: u32 = 2;
pub const OFFER: u32 = 1;
pub const RESPONSE: u32 = 2;
pub const CONFIRMATION: u32 = 3;
pub const PAKE_REQUEST: u32 = 4;
pub const PAKE_RESPONSE: u32 = 5;
pub const AUTHORIZED_KEYS: u32 = 0;
pub const PASSWORD: u32 = 1;
pub const X25519: u32 = 1;
pub const AES_256_GCM: u32 = 1;
pub const KDF_SALT: &[u8] = b"omt-terminal-auth-v2-x25519";
pub const KEY_CONFIRM: &[u8] = b"omt-terminal-auth-v2-device";

const OFFER_DOMAIN: &[u8] = b"omt-terminal-auth-v2-offer";
const RESPONSE_DOMAIN: &[u8] = b"omt-terminal-auth-v2-response";
const CONFIRMATION_DOMAIN: &[u8] = b"omt-terminal-auth-v2-confirm";

#[derive(Debug, thiserror::Error)]
#[error("unsupported or malformed terminal identity handshake")]
pub struct InvalidHandshake;

fn field(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), InvalidHandshake> {
    let len = u16::try_from(bytes.len()).map_err(|_| InvalidHandshake)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn key(algorithm: u32, raw: &[u8]) -> Result<IdentityPublicKey, InvalidHandshake> {
    let algorithm = IdentitySignatureAlgorithm::from_wire(algorithm).ok_or(InvalidHandshake)?;
    IdentityPublicKey::from_bytes(algorithm, raw).ok_or(InvalidHandshake)
}

pub fn profile_bytes(
    profile: &TerminalIdentityHandshake,
    flight: u32,
) -> Result<[u8; 7], InvalidHandshake> {
    if profile.version != VERSION
        || profile.flight != flight
        || profile.key_exchange != X25519
        || profile.aead != AES_256_GCM
        || !matches!(profile.authorization, AUTHORIZED_KEYS | PASSWORD)
        || IdentitySignatureAlgorithm::from_wire(profile.browser_signature).is_none()
        || !(profile.device_signature == 0 && matches!(flight, OFFER | PAKE_REQUEST)
            || IdentitySignatureAlgorithm::from_wire(profile.device_signature).is_some())
        || profile.device_id.is_empty()
        || profile.device_id.len() > 128
    {
        return Err(InvalidHandshake);
    }
    Ok([
        profile.version as u8,
        profile.flight as u8,
        profile.browser_signature as u8,
        profile.device_signature as u8,
        profile.key_exchange as u8,
        profile.aead as u8,
        profile.authorization as u8,
    ])
}

pub fn offer_message(
    sid: &str,
    body: &AuthBody,
) -> Result<(Vec<u8>, IdentityPublicKey), InvalidHandshake> {
    let profile = body.identity_handshake.as_ref().ok_or(InvalidHandshake)?;
    if sid.is_empty() || sid.len() > 128 || body.ecdh_pub.len() != 32 {
        return Err(InvalidHandshake);
    }
    let browser_key = key(profile.browser_signature, &body.pubkey_raw)?;
    let mut out = Vec::with_capacity(320);
    out.extend_from_slice(OFFER_DOMAIN);
    out.extend_from_slice(&profile_bytes(profile, OFFER)?);
    field(&mut out, sid.as_bytes())?;
    field(&mut out, profile.device_id.as_bytes())?;
    out.extend_from_slice(&body.ecdh_pub);
    field(&mut out, &body.pubkey_raw)?;
    match profile.authorization {
        PASSWORD if !body.pake_finish.is_empty() && body.auth_issued_at != 0 => {
            field(&mut out, &body.pake_finish)?;
            out.push(u8::from(body.register_key));
            out.extend_from_slice(&body.auth_issued_at.to_be_bytes());
        }
        AUTHORIZED_KEYS
            if body.pake_finish.is_empty() && !body.register_key && body.auth_issued_at == 0 => {}
        _ => return Err(InvalidHandshake),
    }
    Ok((out, browser_key))
}

pub fn response_message(
    offer_message: &[u8],
    offer: &TerminalIdentityHandshake,
    body: &AuthBody,
) -> Result<Vec<u8>, InvalidHandshake> {
    let profile = body.identity_handshake.as_ref().ok_or(InvalidHandshake)?;
    if profile.device_id != offer.device_id
        || profile.browser_signature != offer.browser_signature
        || profile.authorization != offer.authorization
        || (offer.device_signature != 0 && profile.device_signature != offer.device_signature)
        || body.ecdh_pub.len() != 32
        || body.reconnect_token.len() != 32
        || body.key_confirm.len() != 32
        || !matches!(body.bootstrap_fingerprint.len(), 0 | 32)
    {
        return Err(InvalidHandshake);
    }
    key(profile.device_signature, &body.pubkey_raw)?;
    let mut out = Vec::with_capacity(560);
    out.extend_from_slice(RESPONSE_DOMAIN);
    out.extend_from_slice(&profile_bytes(profile, RESPONSE)?);
    field(&mut out, offer_message)?;
    out.extend_from_slice(&body.ecdh_pub);
    field(&mut out, &body.pubkey_raw)?;
    out.extend_from_slice(&body.reconnect_token);
    out.extend_from_slice(&body.key_confirm);
    field(&mut out, &body.bootstrap_fingerprint)?;
    Ok(out)
}

pub fn confirmation_message(response_message: &[u8]) -> Vec<u8> {
    [CONFIRMATION_DOMAIN, response_message].concat()
}
