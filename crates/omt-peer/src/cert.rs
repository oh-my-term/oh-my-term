//! `PeerAccountCert`: omts-issued proof that a peer public key belongs to an
//! account. The certificate is what lets a fully offline LAN connection verify
//! "same account" without contacting the server.
//!
//! Encoding: `[kid 8][payload_len u16 BE][payload][sig 64]`, where `payload`
//! is the canonical signature input and `sig` is the deployment key's Ed25519
//! signature over it.

use crate::domains::{constant_time_eq, DOMAIN_ACCOUNT_CERT};
use crate::{PeerError, Result};

pub const CERT_MAX_TTL_SECS: i64 = 86_400;
pub const CLOCK_SLACK_SECS: i64 = 300;
pub const KID_LEN: usize = 8;
pub const SERVER_ID_LEN: usize = 16;
pub const PUBKEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAccountCert {
    pub kid: [u8; KID_LEN],
    pub server_id: [u8; SERVER_ID_LEN],
    pub user_id: String,
    pub peer_pubkey: [u8; PUBKEY_LEN],
    pub auth_ver: u64,
    pub issued_at: i64,
    pub expires_at: i64,
    pub signature: [u8; SIGNATURE_LEN],
}

fn put_str16(out: &mut Vec<u8>, value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    let len = u16::try_from(bytes.len())
        .map_err(|_| PeerError::Cert("user id is too long for a certificate"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// Canonical bytes covered by the deployment signature.
pub fn cert_payload(
    server_id: &[u8; SERVER_ID_LEN],
    user_id: &str,
    peer_pubkey: &[u8; PUBKEY_LEN],
    auth_ver: u64,
    issued_at: i64,
    expires_at: i64,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(DOMAIN_ACCOUNT_CERT);
    out.extend_from_slice(server_id);
    put_str16(&mut out, user_id)?;
    out.extend_from_slice(peer_pubkey);
    out.extend_from_slice(&auth_ver.to_be_bytes());
    out.extend_from_slice(&issued_at.to_be_bytes());
    out.extend_from_slice(&expires_at.to_be_bytes());
    Ok(out)
}

impl PeerAccountCert {
    pub fn payload(&self) -> Result<Vec<u8>> {
        cert_payload(
            &self.server_id,
            &self.user_id,
            &self.peer_pubkey,
            self.auth_ver,
            self.issued_at,
            self.expires_at,
        )
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let payload = self.payload()?;
        let len = u16::try_from(payload.len())
            .map_err(|_| PeerError::Cert("certificate payload is too long"))?;
        let mut out = Vec::with_capacity(KID_LEN + 2 + payload.len() + SIGNATURE_LEN);
        out.extend_from_slice(&self.kid);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&payload);
        out.extend_from_slice(&self.signature);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < KID_LEN + 2 + SIGNATURE_LEN {
            return Err(PeerError::Cert("certificate is truncated"));
        }
        let kid: [u8; KID_LEN] = bytes[..KID_LEN].try_into().unwrap();
        let payload_len =
            u16::from_be_bytes([bytes[KID_LEN], bytes[KID_LEN + 1]]) as usize;
        let payload_end = KID_LEN + 2 + payload_len;
        if payload_end + SIGNATURE_LEN != bytes.len() {
            return Err(PeerError::Cert("certificate length is inconsistent"));
        }
        let payload = &bytes[KID_LEN + 2..payload_end];
        let signature: [u8; SIGNATURE_LEN] = bytes[payload_end..].try_into().unwrap();

        let mut cursor = 0usize;
        let prefix = DOMAIN_ACCOUNT_CERT;
        if payload.len() < prefix.len() + SERVER_ID_LEN + 2 + PUBKEY_LEN + 8 + 8 + 8
            || &payload[..prefix.len()] != prefix
        {
            return Err(PeerError::Cert("certificate payload domain mismatch"));
        }
        cursor += prefix.len();
        let server_id: [u8; SERVER_ID_LEN] =
            payload[cursor..cursor + SERVER_ID_LEN].try_into().unwrap();
        cursor += SERVER_ID_LEN;
        let user_len = u16::from_be_bytes([payload[cursor], payload[cursor + 1]]) as usize;
        cursor += 2;
        if user_len == 0 || user_len > 255 {
            return Err(PeerError::Cert("certificate user id length out of range"));
        }
        let user_end = cursor
            .checked_add(user_len)
            .ok_or(PeerError::Cert("certificate user id length overflow"))?;
        if user_end + PUBKEY_LEN + 24 != payload.len() {
            return Err(PeerError::Cert("certificate payload length is inconsistent"));
        }
        let user_id = std::str::from_utf8(&payload[cursor..user_end])
            .map_err(|_| PeerError::Cert("certificate user id is not UTF-8"))?
            .to_string();
        cursor = user_end;
        let peer_pubkey: [u8; PUBKEY_LEN] = payload[cursor..cursor + PUBKEY_LEN]
            .try_into()
            .unwrap();
        cursor += PUBKEY_LEN;
        let auth_ver = u64::from_be_bytes(payload[cursor..cursor + 8].try_into().unwrap());
        cursor += 8;
        let issued_at = i64::from_be_bytes(payload[cursor..cursor + 8].try_into().unwrap());
        cursor += 8;
        let expires_at = i64::from_be_bytes(payload[cursor..cursor + 8].try_into().unwrap());

        Ok(Self {
            kid,
            server_id,
            user_id,
            peer_pubkey,
            auth_ver,
            issued_at,
            expires_at,
            signature,
        })
    }

    /// Verify the deployment signature against a trusted `(kid, pubkey)` set.
    pub fn verify_signature(&self, trusted_keys: &[([u8; KID_LEN], [u8; PUBKEY_LEN])]) -> Result<()> {
        use ed25519_dalek::{Signature, VerifyingKey};
        let Some((_, key)) = trusted_keys.iter().find(|(kid, _)| *kid == self.kid) else {
            return Err(PeerError::Cert("certificate kid is not trusted"));
        };
        let verifying = VerifyingKey::from_bytes(key)
            .map_err(|_| PeerError::Cert("trusted deployment key is malformed"))?;
        let signature = Signature::from_bytes(&self.signature);
        let payload = self.payload()?;
        verifying
            .verify_strict(&payload, &signature)
            .map_err(|_| PeerError::Cert("certificate signature mismatch"))
    }

    /// Checks shared by installing our own certificate and verifying a
    /// peer's certificate. The caller adds the direction-specific key check.
    fn validate_common(
        &self,
        trusted_keys: &[([u8; KID_LEN], [u8; PUBKEY_LEN])],
        server_id: &[u8; SERVER_ID_LEN],
        user_id: &str,
        min_auth_ver: u64,
        now_unix: i64,
    ) -> Result<()> {
        self.verify_signature(trusted_keys)?;
        if &self.server_id != server_id {
            return Err(PeerError::Cert("certificate is for another deployment"));
        }
        if self.user_id != user_id {
            return Err(PeerError::Cert("certificate is for another account"));
        }
        let ttl = self
            .expires_at
            .checked_sub(self.issued_at)
            .ok_or(PeerError::Cert("certificate validity window overflows"))?;
        if ttl < 0 {
            return Err(PeerError::Cert("certificate validity window is inverted"));
        }
        if ttl > CERT_MAX_TTL_SECS {
            return Err(PeerError::Cert("certificate TTL exceeds the hard cap"));
        }
        let future_limit = now_unix
            .checked_add(CLOCK_SLACK_SECS)
            .ok_or(PeerError::Cert("clock arithmetic overflow"))?;
        if self.issued_at > future_limit {
            return Err(PeerError::Cert("certificate is issued in the future"));
        }
        let expiry_slack = self
            .expires_at
            .checked_add(CLOCK_SLACK_SECS)
            .ok_or(PeerError::Cert("certificate expiry overflows"))?;
        if expiry_slack <= now_unix {
            return Err(PeerError::Cert("certificate has expired"));
        }
        if self.auth_ver < min_auth_ver {
            return Err(PeerError::Cert("certificate auth generation is stale"));
        }
        Ok(())
    }

    /// Local install path: the certificate must name THIS device. The
    /// handshake path's `peer_pubkey != local_pubkey` rule must not apply
    /// here, or a freshly issued certificate could never be installed
    /// (codex round-2 P0).
    pub fn validate_local_install(
        &self,
        trusted_keys: &[([u8; KID_LEN], [u8; PUBKEY_LEN])],
        local_server_id: &[u8; SERVER_ID_LEN],
        local_user_id: &str,
        local_pubkey: &[u8; PUBKEY_LEN],
        min_auth_ver: u64,
        now_unix: i64,
    ) -> Result<()> {
        self.validate_common(trusted_keys, local_server_id, local_user_id, min_auth_ver, now_unix)?;
        if &self.peer_pubkey != local_pubkey {
            return Err(PeerError::Cert(
                "certificate does not name this device",
            ));
        }
        Ok(())
    }

    /// Strict peer validation used by both ends of the handshake
    /// (design §3.2.3): the certificate key must be the key proven in the
    /// handshake, and it must not be the local key (self-connection).
    #[allow(clippy::too_many_arguments)]
    pub fn validate_for_handshake(
        &self,
        trusted_keys: &[([u8; KID_LEN], [u8; PUBKEY_LEN])],
        local_server_id: &[u8; SERVER_ID_LEN],
        local_user_id: &str,
        local_pubkey: &[u8; PUBKEY_LEN],
        handshake_pubkey: &[u8; PUBKEY_LEN],
        min_auth_ver: u64,
        now_unix: i64,
    ) -> Result<()> {
        self.validate_common(trusted_keys, local_server_id, local_user_id, min_auth_ver, now_unix)?;
        if &self.peer_pubkey != handshake_pubkey {
            return Err(PeerError::Cert(
                "certificate public key does not match the handshake key",
            ));
        }
        if &self.peer_pubkey == local_pubkey {
            return Err(PeerError::Cert("certificate names the local peer"));
        }
        Ok(())
    }
}

/// Sign a certificate payload with the deployment key (used by omts and by the
/// test vectors). The `kid` must identify the signing key.
#[allow(clippy::too_many_arguments)]
pub fn sign_cert(
    signing_key: &ed25519_dalek::SigningKey,
    kid: [u8; KID_LEN],
    server_id: [u8; SERVER_ID_LEN],
    user_id: &str,
    peer_pubkey: [u8; PUBKEY_LEN],
    auth_ver: u64,
    issued_at: i64,
    expires_at: i64,
) -> Result<PeerAccountCert> {
    use ed25519_dalek::Signer;
    let payload = cert_payload(&server_id, user_id, &peer_pubkey, auth_ver, issued_at, expires_at)?;
    let signature = signing_key.sign(&payload).to_bytes();
    Ok(PeerAccountCert {
        kid,
        server_id,
        user_id: user_id.to_string(),
        peer_pubkey,
        auth_ver,
        issued_at,
        expires_at,
        signature,
    })
}

/// True when `a` and `b` are the same bytes (constant time).
pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    constant_time_eq(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[test]
    fn certificate_roundtrip_and_validation() {
        let deployment = key(1);
        let peer = key(2);
        let server_id = [7u8; 16];
        let kid = [3u8; 8];
        let cert = sign_cert(
            &deployment,
            kid,
            server_id,
            "user-1",
            peer.verifying_key().to_bytes(),
            5,
            1_000,
            1_000 + 3_600,
        )
        .unwrap();
        let bytes = cert.encode().unwrap();
        let decoded = PeerAccountCert::decode(&bytes).unwrap();
        assert_eq!(decoded, cert);
        let trusted = [(kid, deployment.verifying_key().to_bytes())];
        decoded
            .validate_for_handshake(
                &trusted,
                &server_id,
                "user-1",
                &key(9).verifying_key().to_bytes(),
                &peer.verifying_key().to_bytes(),
                4,
                1_010,
            )
            .unwrap();
        // Local install accepts the certificate that names this device, and
        // the handshake path refuses it as a self-connection.
        decoded
            .validate_local_install(
                &trusted,
                &server_id,
                "user-1",
                &peer.verifying_key().to_bytes(),
                4,
                1_010,
            )
            .unwrap();
        assert!(decoded
            .validate_local_install(
                &trusted,
                &server_id,
                "user-1",
                &key(9).verifying_key().to_bytes(),
                4,
                1_010,
            )
            .is_err());
        assert!(decoded
            .validate_for_handshake(
                &trusted,
                &server_id,
                "user-1",
                &peer.verifying_key().to_bytes(),
                &peer.verifying_key().to_bytes(),
                4,
                1_010,
            )
            .is_err());
    }

    #[test]
    fn certificate_rejects_wrong_account_and_stale_generation() {
        let deployment = key(1);
        let peer = key(2);
        let server_id = [7u8; 16];
        let kid = [3u8; 8];
        let cert = sign_cert(
            &deployment,
            kid,
            server_id,
            "user-1",
            peer.verifying_key().to_bytes(),
            5,
            1_000,
            2_000,
        )
        .unwrap();
        let trusted = [(kid, deployment.verifying_key().to_bytes())];
        let local = key(9).verifying_key().to_bytes();
        assert!(matches!(
            cert.validate_for_handshake(
                &trusted,
                &server_id,
                "user-2",
                &local,
                &peer.verifying_key().to_bytes(),
                1,
                1_100
            ),
            Err(PeerError::Cert(_))
        ));
        assert!(matches!(
            cert.validate_for_handshake(
                &trusted,
                &server_id,
                "user-1",
                &local,
                &peer.verifying_key().to_bytes(),
                6,
                1_100
            ),
            Err(PeerError::Cert(_))
        ));
    }

    #[test]
    fn certificate_rejects_tampering_and_future_issue() {
        let deployment = key(1);
        let peer = key(2);
        let server_id = [7u8; 16];
        let kid = [3u8; 8];
        let mut cert = sign_cert(
            &deployment,
            kid,
            server_id,
            "user-1",
            peer.verifying_key().to_bytes(),
            5,
            10_000,
            12_000,
        )
        .unwrap();
        let trusted = [(kid, deployment.verifying_key().to_bytes())];
        let local = key(9).verifying_key().to_bytes();
        cert.auth_ver = 6;
        assert!(matches!(
            cert.validate_for_handshake(
                &trusted,
                &server_id,
                "user-1",
                &local,
                &peer.verifying_key().to_bytes(),
                1,
                10_100
            ),
            Err(PeerError::Cert(_))
        ));

        let future = sign_cert(
            &deployment,
            kid,
            server_id,
            "user-1",
            peer.verifying_key().to_bytes(),
            5,
            20_000,
            20_600,
        )
        .unwrap();
        assert!(matches!(
            future.validate_for_handshake(
                &trusted,
                &server_id,
                "user-1",
                &local,
                &peer.verifying_key().to_bytes(),
                1,
                10_100
            ),
            Err(PeerError::Cert(_))
        ));
    }
}
