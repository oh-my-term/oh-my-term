use crate::identity_signature::{IdentityPublicKey, IdentitySignatureAlgorithm};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use thiserror::Error;

pub const DOMAIN_TAG: &[u8] = b"omt-v3-authorize-pubkey\0";
pub const NONCE_LEN: usize = 16;
pub const PUBKEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;
pub const ISSUED_AT_SKEW_SECS: i64 = 300;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthorizePubkeyIntentError {
    #[error("device_id rejected: must be ASCII [A-Za-z0-9._-]+ and 1..=64 bytes: {0:?}")]
    BadDeviceId(String),
    #[error(
        "public key line contains authorized_keys options; paste only the public key and optional comment"
    )]
    OptionsNotAllowed,
    #[error("public key must be ssh-ed25519 or ecdsa-sha2-nistp384")]
    NotEd25519,
    #[error("failed to parse public key: {0}")]
    BadPublicKey(String),
    #[error("nonce length {0} != {NONCE_LEN}")]
    BadNonceLen(usize),
    #[error("signature length {0} != {SIGNATURE_LEN}")]
    BadSignatureLen(usize),
    #[error(
        "issued_at {issued_at} drifts from now {now} by more than {ISSUED_AT_SKEW_SECS}s (delta={delta}s)"
    )]
    IssuedAtSkew {
        issued_at: i64,
        now: i64,
        delta: u64,
    },
    #[error("Ed25519 signature verification failed")]
    BadSignature,
}

fn validate_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn put_u16(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u16).to_be_bytes());
}

fn read_ssh_string<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
) -> Result<&'a [u8], AuthorizePubkeyIntentError> {
    if bytes.len().saturating_sub(*pos) < 4 {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(
            "truncated string length".to_string(),
        ));
    }
    let len = u32::from_be_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
    ]) as usize;
    *pos += 4;
    if bytes.len().saturating_sub(*pos) < len {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(
            "truncated string body".to_string(),
        ));
    }
    let out = &bytes[*pos..*pos + len];
    *pos += len;
    Ok(out)
}

fn validate_ssh_blob(algorithm: &str, encoded: &str) -> Result<(), AuthorizePubkeyIntentError> {
    use base64::Engine;

    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| AuthorizePubkeyIntentError::BadPublicKey(e.to_string()))?;
    let mut pos = 0;
    let key_type = read_ssh_string(&decoded, &mut pos)?;
    if key_type != algorithm.as_bytes() {
        return Err(AuthorizePubkeyIntentError::NotEd25519);
    }
    if algorithm == "ecdsa-sha2-nistp384" && read_ssh_string(&decoded, &mut pos)? != b"nistp384" {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(
            "wrong ECDSA curve".into(),
        ));
    }
    let pubkey = read_ssh_string(&decoded, &mut pos)?;
    if algorithm == "ssh-ed25519" && pubkey.len() != PUBKEY_LEN {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(format!(
            "ed25519 key length {} != {PUBKEY_LEN}",
            pubkey.len()
        )));
    }
    if algorithm == "ecdsa-sha2-nistp384"
        && IdentityPublicKey::from_bytes(IdentitySignatureAlgorithm::EcdsaP384Sha384, pubkey)
            .is_none()
    {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(
            "invalid P-384 point".into(),
        ));
    }
    if pos != decoded.len() {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(
            "trailing key data".to_string(),
        ));
    }
    Ok(())
}

pub fn canonicalize_authorize_pubkey(input: &str) -> Result<String, AuthorizePubkeyIntentError> {
    let trimmed = input.trim();
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let supported = |name: &str| matches!(name, "ssh-ed25519" | "ecdsa-sha2-nistp384");
    if !parts.first().is_some_and(|part| supported(part)) {
        if parts.iter().skip(1).any(|part| supported(part)) {
            return Err(AuthorizePubkeyIntentError::OptionsNotAllowed);
        }
        return Err(AuthorizePubkeyIntentError::NotEd25519);
    }
    if parts.len() < 2 {
        return Err(AuthorizePubkeyIntentError::BadPublicKey(
            "missing key body".to_string(),
        ));
    }
    let normalized = format!("{} {}", parts[0], parts[1]);
    validate_ssh_blob(parts[0], parts[1])?;
    Ok(normalized)
}

pub fn canonical_authorize_pubkey_message(
    device_id: &str,
    target_pubkey: &str,
    nonce: &[u8],
    issued_at: i64,
) -> Result<Vec<u8>, AuthorizePubkeyIntentError> {
    if !validate_ident(device_id) {
        return Err(AuthorizePubkeyIntentError::BadDeviceId(
            device_id.to_string(),
        ));
    }
    if nonce.len() != NONCE_LEN {
        return Err(AuthorizePubkeyIntentError::BadNonceLen(nonce.len()));
    }
    let canonical_key = canonicalize_authorize_pubkey(target_pubkey)?;
    let mut out = Vec::with_capacity(
        DOMAIN_TAG.len() + 2 + device_id.len() + 2 + canonical_key.len() + nonce.len() + 8,
    );
    out.extend_from_slice(DOMAIN_TAG);
    put_u16(&mut out, device_id.len());
    out.extend_from_slice(device_id.as_bytes());
    put_u16(&mut out, canonical_key.len());
    out.extend_from_slice(canonical_key.as_bytes());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&issued_at.to_be_bytes());
    Ok(out)
}

pub fn sign_intent(
    sk: &SigningKey,
    device_id: &str,
    target_pubkey: &str,
    nonce: &[u8],
    issued_at: i64,
) -> Result<[u8; SIGNATURE_LEN], AuthorizePubkeyIntentError> {
    let payload = canonical_authorize_pubkey_message(device_id, target_pubkey, nonce, issued_at)?;
    Ok(sk.sign(&payload).to_bytes())
}

pub fn verify_intent(
    vk: &VerifyingKey,
    device_id: &str,
    target_pubkey: &str,
    nonce: &[u8],
    issued_at: i64,
    sig: &[u8],
) -> Result<(), AuthorizePubkeyIntentError> {
    if sig.len() != SIGNATURE_LEN {
        return Err(AuthorizePubkeyIntentError::BadSignatureLen(sig.len()));
    }
    let sig_bytes: [u8; SIGNATURE_LEN] = sig
        .try_into()
        .map_err(|_| AuthorizePubkeyIntentError::BadSignatureLen(sig.len()))?;
    let signature = Signature::from_bytes(&sig_bytes);
    let payload = canonical_authorize_pubkey_message(device_id, target_pubkey, nonce, issued_at)?;
    vk.verify_strict(&payload, &signature)
        .map_err(|_| AuthorizePubkeyIntentError::BadSignature)
}

pub fn check_issued_at(issued_at: i64, now: i64) -> Result<(), AuthorizePubkeyIntentError> {
    let delta = now.abs_diff(issued_at);
    if delta > ISSUED_AT_SKEW_SECS as u64 {
        Err(AuthorizePubkeyIntentError::IssuedAtSkew {
            issued_at,
            now,
            delta,
        })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{SigningKey, VerifyingKey};

    const KEY_WITH_COMMENT: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA phone";

    #[test]
    fn canonicalize_pubkey_strips_comment_and_trailing_space() {
        let got = canonicalize_authorize_pubkey(KEY_WITH_COMMENT).unwrap();
        assert_eq!(
            got,
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        );
    }

    #[test]
    fn canonicalize_rejects_options_prefix() {
        let err = canonicalize_authorize_pubkey(
            "from=\"127.0.0.1\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        )
        .unwrap_err();
        assert!(format!("{err}").contains("options"));
    }

    #[test]
    fn canonicalize_rejects_options_prefix_with_tab_separator() {
        let err = canonicalize_authorize_pubkey(
            "from=\"127.0.0.1\"\tssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        )
        .unwrap_err();
        assert!(format!("{err}").contains("options"));
    }

    #[test]
    fn canonical_message_starts_with_domain_tag() {
        let nonce = [1u8; NONCE_LEN];
        let msg =
            canonical_authorize_pubkey_message("dev-1", KEY_WITH_COMMENT, &nonce, 1_778_140_633)
                .unwrap();
        assert!(msg.starts_with(DOMAIN_TAG));
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let sk = {
            let mut b = [0u8; 32];
            getrandom::fill(&mut b).expect("entropy");
            SigningKey::from_bytes(&b)
        };
        let vk = VerifyingKey::from(&sk);
        let nonce = [2u8; NONCE_LEN];
        let sig = sign_intent(&sk, "dev-1", KEY_WITH_COMMENT, &nonce, 1_778_140_633).unwrap();
        verify_intent(&vk, "dev-1", KEY_WITH_COMMENT, &nonce, 1_778_140_633, &sig).unwrap();
    }

    #[test]
    fn verify_rejects_weak_pubkey_signature() {
        let weak_pubkey = [
            236, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 127,
        ];
        let signature = [
            146, 4, 79, 148, 215, 169, 229, 63, 133, 75, 250, 34, 211, 139, 37, 229, 243, 187, 181,
            242, 224, 92, 249, 148, 76, 63, 219, 7, 37, 166, 126, 110, 231, 148, 102, 27, 248, 74,
            108, 116, 62, 203, 11, 134, 62, 211, 42, 65, 64, 132, 2, 247, 110, 224, 111, 43, 17,
            24, 27, 208, 196, 29, 79, 10,
        ];
        let vk = VerifyingKey::from_bytes(&weak_pubkey).unwrap();
        let nonce = [2u8; NONCE_LEN];
        let err = verify_intent(
            &vk,
            "dev-1",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            &nonce,
            1_778_140_633,
            &signature,
        )
        .unwrap_err();
        assert_eq!(err, AuthorizePubkeyIntentError::BadSignature);
    }

    #[test]
    fn check_issued_at_extreme_values_returns_skew_without_panic() {
        let err = check_issued_at(i64::MIN, i64::MAX).unwrap_err();
        assert!(matches!(
            err,
            AuthorizePubkeyIntentError::IssuedAtSkew { .. }
        ));
    }
}
