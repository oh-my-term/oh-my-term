use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::{SigningKey, pkcs8::DecodePrivateKey, pkcs8::EncodePrivateKey};
use omt_common::identity_signature::{
    IdentityPublicKey, IdentitySignatureAlgorithm, IdentitySigningKey,
};
use rand_core::OsRng;
use sha2::{Digest, Sha256};

use crate::error::{MobileError, Result};

/// Per-device signing identity.
#[derive(Debug)]
#[derive(Clone)]
pub struct Identity {
    signing_key: IdentitySigningKey,
}

impl Identity {
    #[cfg(test)]
    pub fn generate() -> Self {
        Self::generate_for(IdentitySignatureAlgorithm::Ed25519)
    }

    pub fn generate_for(algorithm: IdentitySignatureAlgorithm) -> Self {
        let signing_key = match algorithm {
            IdentitySignatureAlgorithm::Ed25519 => {
                IdentitySigningKey::Ed25519(SigningKey::generate(&mut OsRng))
            }
            IdentitySignatureAlgorithm::EcdsaP384Sha384 => {
                IdentitySigningKey::EcdsaP384Sha384(p384::ecdsa::SigningKey::random(&mut OsRng))
            }
        };
        Self { signing_key }
    }

    pub fn from_signing_key(signing_key: IdentitySigningKey) -> Self {
        Self { signing_key }
    }

    pub fn from_pkcs8_pem(pem: &str) -> Result<Self> {
        if let Ok(key) = SigningKey::from_pkcs8_pem(pem) {
            return Ok(Self::from_signing_key(IdentitySigningKey::Ed25519(key)));
        }
        let key = p384::ecdsa::SigningKey::from_pkcs8_pem(pem)
            .map_err(|e| MobileError::Identity(format!("invalid PKCS#8 PEM: {e}")))?;
        Ok(Self::from_signing_key(IdentitySigningKey::EcdsaP384Sha384(
            key,
        )))
    }

    pub(crate) fn from_pkcs8_der(der: &[u8]) -> Result<Self> {
        if let Ok(key) = SigningKey::from_pkcs8_der(der) {
            return Ok(Self::from_signing_key(IdentitySigningKey::Ed25519(key)));
        }
        let key = p384::ecdsa::SigningKey::from_pkcs8_der(der)
            .map_err(|e| MobileError::Identity(format!("invalid PKCS#8 DER: {e}")))?;
        Ok(Self::from_signing_key(IdentitySigningKey::EcdsaP384Sha384(
            key,
        )))
    }

    pub fn to_pkcs8_pem(&self) -> Result<String> {
        let pem = match &self.signing_key {
            IdentitySigningKey::Ed25519(key) => key.to_pkcs8_pem(pkcs8::LineEnding::LF),
            IdentitySigningKey::EcdsaP384Sha384(key) => key.to_pkcs8_pem(pkcs8::LineEnding::LF),
        }
        .map_err(|e| MobileError::Identity(format!("PEM encode error: {e}")))?;
        Ok(pem.to_string())
    }

    pub(crate) fn to_pkcs8_der(&self) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let der = match &self.signing_key {
            IdentitySigningKey::Ed25519(key) => key.to_pkcs8_der(),
            IdentitySigningKey::EcdsaP384Sha384(key) => key.to_pkcs8_der(),
        }
        .map_err(|e| MobileError::Identity(format!("DER encode error: {e}")))?;
        Ok(zeroize::Zeroizing::new(der.as_bytes().to_vec()))
    }

    pub fn public_key(&self) -> IdentityPublicKey {
        self.signing_key.public_key()
    }

    pub fn public_key_bytes(&self) -> Vec<u8> {
        self.public_key().to_bytes()
    }

    pub fn to_webcrypto_jwk(&self) -> serde_json::Value {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
        match &self.signing_key {
            IdentitySigningKey::Ed25519(key) => serde_json::json!({
                "kty": "OKP", "crv": "Ed25519", "d": B64URL.encode(key.to_bytes()), "x": B64URL.encode(key.verifying_key().as_bytes()),
            }),
            IdentitySigningKey::EcdsaP384Sha384(key) => {
                let point = key.verifying_key().to_encoded_point(false);
                serde_json::json!({
                    "kty": "EC", "crv": "P-384", "d": B64URL.encode(key.to_bytes()),
                    "x": B64URL.encode(&point.as_bytes()[1..49]), "y": B64URL.encode(&point.as_bytes()[49..]),
                })
            }
        }
    }

    pub fn public_key_b64(&self) -> String {
        BASE64.encode(self.public_key_bytes())
    }

    pub fn from_webcrypto_jwk(jwk: &serde_json::Value) -> Result<Self> {
        let secret = zeroize::Zeroizing::new(jwk_bytes(jwk, "d")?);
        let signing_key = match (jwk["kty"].as_str(), jwk["crv"].as_str()) {
            (Some("OKP"), Some("Ed25519")) => ed25519_from_jwk(jwk, &secret)?,
            (Some("EC"), Some("P-384")) => p384_from_jwk(jwk, &secret)?,
            _ => {
                return Err(MobileError::Identity(
                    "unsupported terminal identity JWK".into(),
                ));
            }
        };
        Ok(Self { signing_key })
    }

    pub fn fingerprint(&self) -> String {
        omt_common::crypto::hex_lower(&Sha256::digest(self.public_key_bytes()))
    }

    pub fn ssh_fingerprint(&self) -> String {
        use base64::engine::general_purpose::STANDARD_NO_PAD;
        format!(
            "SHA256:{}",
            STANDARD_NO_PAD.encode(Sha256::digest(self.public_key().openssh_blob()))
        )
    }

    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        self.signing_key.sign(msg)
    }
}

fn jwk_bytes(jwk: &serde_json::Value, name: &str) -> Result<Vec<u8>> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    URL_SAFE_NO_PAD
        .decode(jwk[name].as_str().unwrap_or_default())
        .map_err(|e| MobileError::Identity(format!("bad JWK {name}: {e}")))
}

fn ed25519_from_jwk(jwk: &serde_json::Value, secret: &[u8]) -> Result<IdentitySigningKey> {
    let seed = secret
        .try_into()
        .map_err(|_| MobileError::Identity("JWK 'd' must be 32 bytes".into()))?;
    let key = SigningKey::from_bytes(seed);
    if jwk["x"].is_string() && jwk_bytes(jwk, "x")? != key.verifying_key().to_bytes() {
        return Err(MobileError::Identity(
            "JWK 'd' does not match its 'x' public half".into(),
        ));
    }
    Ok(IdentitySigningKey::Ed25519(key))
}

fn p384_from_jwk(jwk: &serde_json::Value, secret: &[u8]) -> Result<IdentitySigningKey> {
    if secret.len() != 48 {
        return Err(MobileError::Identity(
            "P-384 JWK 'd' must be 48 bytes".into(),
        ));
    }
    let key = p384::ecdsa::SigningKey::from_slice(secret)
        .map_err(|_| MobileError::Identity("invalid P-384 JWK private key".into()))?;
    let x = jwk_bytes(jwk, "x")?;
    let y = jwk_bytes(jwk, "y")?;
    let point = key.verifying_key().to_encoded_point(false);
    if x.as_slice() != &point.as_bytes()[1..49] || y.as_slice() != &point.as_bytes()[49..] {
        return Err(MobileError::Identity(
            "P-384 JWK coordinates do not match its private key".into(),
        ));
    }
    Ok(IdentitySigningKey::EcdsaP384Sha384(key))
}

pub fn parse_pem_or_jwk(
    input: &str,
    passphrase: Option<&str>,
) -> std::result::Result<Identity, String> {
    let trimmed = input.trim();
    if trimmed.contains("-----BEGIN OPENSSH PRIVATE KEY-----") {
        return identity_from_openssh(trimmed, passphrase);
    }
    if trimmed.contains("-----BEGIN") {
        return Identity::from_pkcs8_pem(trimmed).map_err(|e| format!("invalid PEM: {e}"));
    }
    let jwk: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("input is neither PEM nor JSON JWK: {e}"))?;
    Identity::from_webcrypto_jwk(&jwk).map_err(|e| format!("invalid JWK: {e}"))
}

fn identity_from_openssh(
    input: &str,
    passphrase: Option<&str>,
) -> std::result::Result<Identity, String> {
    let key = ssh_key::PrivateKey::from_openssh(input)
        .map_err(|e| format!("key_file_invalid: failed to parse OpenSSH private key: {e}"))?;
    if !crate::identity_registry::is_terminal_identity_algorithm(&key.algorithm()) {
        return Err(format!(
            "key_file_invalid: unsupported terminal identity algorithm {}",
            key.algorithm().as_str()
        ));
    }
    let key = if key.is_encrypted() {
        let pass = passphrase.ok_or_else(|| "passphrase_required".to_string())?;
        key.decrypt(pass)
            .map_err(|_| "passphrase_invalid".to_string())?
    } else {
        key
    };
    let signing_key = match key.key_data() {
        ssh_key::private::KeypairData::Ed25519(pair) => {
            IdentitySigningKey::Ed25519(SigningKey::from(&pair.private))
        }
        ssh_key::private::KeypairData::Ecdsa(ssh_key::private::EcdsaKeypair::NistP384 {
            private,
            ..
        }) => {
            let key = p384::ecdsa::SigningKey::from_slice(private.as_ref())
                .map_err(|_| "key_file_invalid: invalid P-384 key")?;
            IdentitySigningKey::EcdsaP384Sha384(key)
        }
        _ => return Err("key_file_invalid: unsupported terminal identity key".into()),
    };
    use ssh_encoding::Encode;
    let mut wire = Vec::new();
    key.public_key()
        .key_data()
        .encode(&mut wire)
        .map_err(|e| format!("key_file_invalid: {e}"))?;
    if signing_key.public_key().openssh_blob() != wire {
        return Err("key_file_invalid: public key does not match private key".into());
    }
    Ok(Identity::from_signing_key(signing_key))
}
