//! AES-256-GCM encryption with an Argon2id-derived key.
//!
//! Two storage formats coexist:
//!
//! - **v0 (legacy)** — `base64(nonce[12] || ciphertext)`. The key was
//!   `SHA-256(secret)`. A single SHA-256 round offers essentially no defense
//!   against an offline brute-force of a weak `--crypto-secret`, so all new
//!   writes use v1. We still decrypt v0 ciphertexts produced by older
//!   deployments — they get silently rewritten as v1 the next time the owning
//!   row is updated.
//! - **v1**          — `"v1:" || base64(nonce[12] || ciphertext)`. The key is
//!   `Argon2id(secret, salt=per-deployment, m=64MiB, t=3, p=1)`. The `"v1:"`
//!   prefix is outside the base64 so detection is unambiguous (legacy strings
//!   are pure base64 with no `:` character).
//!
//! Tests construct services via [`CryptoService::for_tests`], which uses
//! intentionally tiny Argon2 parameters so the suite stays fast.

use aes_gcm::{
    Aes256Gcm, Key, Nonce,
    aead::{Aead, KeyInit},
};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use sha2::{Digest, Sha256};
use thiserror::Error;

const V1_PREFIX: &str = "v1:";

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("creating cipher: {0}")]
    Cipher(String),
    #[error("decoding base64: {0}")]
    Base64Decode(#[from] base64::DecodeError),
    #[error("ciphertext too short")]
    TooShort,
    #[error("decrypting: {0}")]
    Decrypt(String),
    #[error("kdf failed: {0}")]
    Kdf(String),
}

/// Lowercase-hex encoding of `bytes` (two ASCII chars per byte).
pub fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02x}").expect("writing to String cannot fail");
    }
    out
}

/// Lowercase-hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

/// Lowercase-hex random id from the OS entropy source (`n_bytes` bytes →
/// `2*n_bytes` chars). Used for server-minted ids that only need
/// unguessability (e2e lease ids), not for credentials.
pub fn random_hex(n_bytes: usize) -> String {
    let mut buf = vec![0u8; n_bytes];
    getrandom::fill(&mut buf).expect("OS entropy source unavailable");
    hex_lower(&buf)
}

/// AES-256-GCM cipher service.
#[derive(Clone)]
pub struct CryptoService {
    /// Argon2id-derived key — used for all encryption (v1 format).
    current_key: [u8; 32],
    /// SHA-256-derived legacy key — used only to decrypt v0 ciphertexts.
    legacy_key: [u8; 32],
}

impl CryptoService {
    /// Production constructor. `salt` must be a stable, per-deployment value
    /// (16+ random bytes persisted to the operator's DB). Encryption uses
    /// Argon2id with the cost parameters OWASP recommends for at-rest key
    /// derivation. Decryption transparently handles both v1 and legacy v0
    /// ciphertexts so existing rows remain readable across the upgrade.
    pub fn new(secret: &str, salt: &[u8]) -> Result<Self, CryptoError> {
        // 64 MiB memory, 3 iterations, 1 lane. ~150ms on a 2024 laptop —
        // one-shot at omts startup, paid once per process.
        let params =
            Params::new(64 * 1024, 3, 1, Some(32)).map_err(|e| CryptoError::Kdf(e.to_string()))?;
        Self::new_with_params(secret, salt, params)
    }

    fn new_with_params(secret: &str, salt: &[u8], params: Params) -> Result<Self, CryptoError> {
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut current_key = [0u8; 32];
        argon2
            .hash_password_into(secret.as_bytes(), salt, &mut current_key)
            .map_err(|e| CryptoError::Kdf(e.to_string()))?;
        let legacy_key: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        Ok(Self {
            current_key,
            legacy_key,
        })
    }

    /// Test-only constructor. Uses Argon2 with intentionally tiny cost
    /// parameters so unit tests stay sub-millisecond. Not suitable for prod.
    pub fn for_tests(secret: &str) -> Self {
        // m_cost ≥ 8 KiB is the lowest argon2 0.5 accepts.
        let params = Params::new(8, 1, 1, Some(32)).expect("test argon2 params are valid");
        Self::new_with_params(secret, b"omt-test-salt-v1", params).expect("test argon2 succeeds")
    }

    /// Encrypt plaintext, returning the v1 wire format: `"v1:" || base64(nonce
    /// || ciphertext_with_tag)`.
    pub fn encrypt(&self, plaintext: &str) -> Result<String, CryptoError> {
        let body = self.seal(plaintext.as_bytes(), &self.current_key)?;
        Ok(format!("{V1_PREFIX}{body}"))
    }

    /// Decrypt either format. Detects v1 by the `"v1:"` prefix; otherwise
    /// assumes legacy v0 (pure base64 of nonce||ciphertext).
    pub fn decrypt(&self, ciphertext: &str) -> Result<String, CryptoError> {
        if let Some(rest) = ciphertext.strip_prefix(V1_PREFIX) {
            self.open(rest, &self.current_key)
        } else {
            self.open(ciphertext, &self.legacy_key)
        }
    }

    fn seal(&self, plaintext: &[u8], key_bytes: &[u8; 32]) -> Result<String, CryptoError> {
        let key =
            Key::<Aes256Gcm>::try_from(key_bytes.as_slice()).expect("key is exactly 32 bytes");
        let cipher = Aes256Gcm::new(&key);

        let mut nonce_bytes = [0u8; 12];
        getrandom::fill(&mut nonce_bytes).expect("OS entropy source unavailable");
        let nonce = Nonce::try_from(nonce_bytes.as_slice()).expect("nonce is exactly 12 bytes");

        let ciphertext = cipher
            .encrypt(&nonce, plaintext)
            .map_err(|e| CryptoError::Cipher(e.to_string()))?;

        let mut sealed = Vec::with_capacity(12 + ciphertext.len());
        sealed.extend_from_slice(&nonce_bytes);
        sealed.extend_from_slice(&ciphertext);
        Ok(BASE64.encode(&sealed))
    }

    fn open(&self, b64: &str, key_bytes: &[u8; 32]) -> Result<String, CryptoError> {
        let data = BASE64.decode(b64)?;
        if data.len() < 12 {
            return Err(CryptoError::TooShort);
        }
        let key =
            Key::<Aes256Gcm>::try_from(key_bytes.as_slice()).expect("key is exactly 32 bytes");
        let cipher = Aes256Gcm::new(&key);
        let nonce = Nonce::try_from(&data[..12]).map_err(|_| CryptoError::TooShort)?;
        let encrypted = &data[12..];
        let plaintext = cipher
            .decrypt(&nonce, encrypted)
            .map_err(|e| CryptoError::Decrypt(e.to_string()))?;
        String::from_utf8(plaintext).map_err(|e| CryptoError::Decrypt(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_lower_encodes_bytes() {
        assert_eq!(hex_lower(&[]), "");
        assert_eq!(hex_lower(&[0x00]), "00");
        assert_eq!(hex_lower(&[0xde, 0xad, 0xbe, 0xef]), "deadbeef");
        assert_eq!(hex_lower(&[0xff, 0x10, 0xa5]), "ff10a5");
    }

    #[test]
    fn sha256_hex_matches_reference_vector() {
        // SHA-256("abc"), well-known reference digest.
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let cases = vec![
            ("simple string", "hello world"),
            ("empty string", ""),
            ("unicode", "こんにちは世界"),
            (
                "long string",
                "the quick brown fox jumps over the lazy dog repeatedly and repeatedly",
            ),
            ("special chars", "key=value&foo=bar\nnewline\ttab"),
        ];

        let cs = CryptoService::for_tests("test-secret");

        for (name, plaintext) in cases {
            let encrypted = cs.encrypt(plaintext).unwrap_or_else(|e| {
                panic!("encrypt({name}) failed: {e}");
            });
            assert!(
                encrypted.starts_with("v1:"),
                "encrypt({name}) must produce v1 wire format, got {encrypted}"
            );
            let decrypted = cs.decrypt(&encrypted).unwrap_or_else(|e| {
                panic!("decrypt({name}) failed: {e}");
            });
            assert_eq!(decrypted, plaintext, "roundtrip mismatch for {name}");
        }
    }

    #[test]
    fn different_plaintexts_produce_different_ciphertexts() {
        let cs = CryptoService::for_tests("test-secret");
        let enc1 = cs.encrypt("plaintext-a").unwrap();
        let enc2 = cs.encrypt("plaintext-b").unwrap();
        assert_ne!(enc1, enc2);
    }

    #[test]
    fn same_plaintext_different_ciphertexts_random_nonce() {
        let cs = CryptoService::for_tests("test-secret");
        let enc1 = cs.encrypt("same-text").unwrap();
        let enc2 = cs.encrypt("same-text").unwrap();
        assert_ne!(enc1, enc2, "same plaintext produced identical ciphertexts");
    }

    #[test]
    fn wrong_key_fails_to_decrypt() {
        let cs = CryptoService::for_tests("test-secret");
        let encrypted = cs.encrypt("secret data").unwrap();

        let wrong_cs = CryptoService::for_tests("wrong-secret");
        assert!(wrong_cs.decrypt(&encrypted).is_err());
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let cs = CryptoService::for_tests("test-secret");
        let encrypted = cs.encrypt("important data").unwrap();

        // strip prefix, flip a bit in the base64 body
        let body = encrypted.strip_prefix("v1:").unwrap();
        let mut raw = BASE64.decode(body).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        let tampered = format!("v1:{}", BASE64.encode(&raw));

        assert!(cs.decrypt(&tampered).is_err());
    }

    #[test]
    fn invalid_base64_fails() {
        let cs = CryptoService::for_tests("test-secret");
        assert!(cs.decrypt("not-valid-base64!!!").is_err());
        assert!(cs.decrypt("v1:not-valid-base64!!!").is_err());
    }

    #[test]
    fn too_short_ciphertext_fails() {
        let cs = CryptoService::for_tests("test-secret");
        let short = BASE64.encode(b"tiny");
        assert!(cs.decrypt(&short).is_err());
        assert!(cs.decrypt(&format!("v1:{short}")).is_err());
    }

    /// Critical: legacy v0 ciphertexts (no `v1:` prefix, SHA-256 key) must
    /// still decrypt — otherwise the upgrade is a data-loss event for every
    /// existing OAuth provider and TOTP secret.
    #[test]
    fn legacy_v0_ciphertext_still_decrypts() {
        // Hand-build a legacy ciphertext using the v0 algorithm.
        let secret = "legacy-secret";
        let legacy_key: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        let key = Key::<Aes256Gcm>::from(legacy_key);
        let cipher = Aes256Gcm::new(&key);
        let mut nonce_bytes = [0u8; 12];
        getrandom::fill(&mut nonce_bytes).expect("OS entropy source unavailable");
        let nonce = Nonce::from(nonce_bytes);
        let ct = cipher
            .encrypt(&nonce, b"legacy plaintext".as_ref())
            .unwrap();
        let mut sealed = Vec::with_capacity(12 + ct.len());
        sealed.extend_from_slice(&nonce_bytes);
        sealed.extend_from_slice(&ct);
        let legacy_wire = BASE64.encode(&sealed);

        // Now decrypt with the new service.
        let cs = CryptoService::new(secret, b"any-salt-since-legacy-doesnt-use-it").unwrap();
        let pt = cs.decrypt(&legacy_wire).expect("legacy must decrypt");
        assert_eq!(pt, "legacy plaintext");

        // And new writes must produce v1 format (not v0).
        let new_wire = cs.encrypt("fresh").unwrap();
        assert!(new_wire.starts_with("v1:"));
    }

    /// The current-key derivation must be salt-sensitive — same secret with
    /// different salts must produce non-interoperable ciphertexts.
    #[test]
    fn salt_changes_current_key() {
        let a = CryptoService::new("shared-secret", b"salt-A-1234567890").unwrap();
        let b = CryptoService::new("shared-secret", b"salt-B-1234567890").unwrap();
        let enc = a.encrypt("payload").unwrap();
        assert!(
            b.decrypt(&enc).is_err(),
            "different salts must not interoperate at the v1 layer"
        );
    }
}
