//! Verification of terminal identity signatures. Callers select the algorithm
//! from trusted state and supply the canonical message for the operation.

use p384::ecdsa::signature::Verifier;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentitySignatureAlgorithm {
    Ed25519,
    EcdsaP384Sha384,
}

impl IdentitySignatureAlgorithm {
    pub fn from_wire(id: u32) -> Option<Self> {
        match id {
            1 => Some(Self::Ed25519),
            2 => Some(Self::EcdsaP384Sha384),
            _ => None,
        }
    }

    pub fn wire_id(self) -> u32 {
        match self {
            Self::Ed25519 => 1,
            Self::EcdsaP384Sha384 => 2,
        }
    }
}

pub enum IdentityPublicKey {
    Ed25519(ed25519_dalek::VerifyingKey),
    EcdsaP384Sha384(p384::ecdsa::VerifyingKey),
}

#[derive(Clone)]
pub enum IdentitySigningKey {
    Ed25519(ed25519_dalek::SigningKey),
    EcdsaP384Sha384(p384::ecdsa::SigningKey),
}

impl std::fmt::Debug for IdentitySigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentitySigningKey")
            .field("algorithm", &self.public_key().algorithm())
            .finish_non_exhaustive()
    }
}

impl IdentitySigningKey {
    pub fn public_key(&self) -> IdentityPublicKey {
        match self {
            Self::Ed25519(key) => IdentityPublicKey::Ed25519(key.verifying_key()),
            Self::EcdsaP384Sha384(key) => IdentityPublicKey::EcdsaP384Sha384(*key.verifying_key()),
        }
    }

    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        use p384::ecdsa::signature::Signer;
        match self {
            Self::Ed25519(key) => key.sign(message).to_bytes().to_vec(),
            Self::EcdsaP384Sha384(key) => {
                let signature: p384::ecdsa::Signature = key.sign(message);
                signature.to_bytes().to_vec()
            }
        }
    }
}

impl IdentityPublicKey {
    /// Intent protobufs retain the historical 32 raw Ed25519 bytes.
    /// An extensible key begins with its algorithm ID and canonical key bytes.
    pub fn from_intent_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() == 32 {
            return Self::from_bytes(IdentitySignatureAlgorithm::Ed25519, bytes);
        }
        let (&tag, raw) = bytes.split_first()?;
        let algorithm = IdentitySignatureAlgorithm::from_wire(u32::from(tag))?;
        if algorithm == IdentitySignatureAlgorithm::Ed25519 {
            return None;
        }
        Self::from_bytes(algorithm, raw)
    }

    pub fn to_intent_bytes(&self) -> Vec<u8> {
        let raw = self.to_bytes();
        match self.algorithm() {
            IdentitySignatureAlgorithm::Ed25519 => raw,
            algorithm => [[algorithm.wire_id() as u8].as_slice(), &raw].concat(),
        }
    }

    pub fn openssh_blob(&self) -> Vec<u8> {
        let mut blob = Vec::new();
        let mut push = |bytes: &[u8]| {
            blob.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            blob.extend_from_slice(bytes);
        };
        match self {
            Self::Ed25519(key) => {
                push(b"ssh-ed25519");
                push(key.as_bytes());
            }
            Self::EcdsaP384Sha384(key) => {
                push(b"ecdsa-sha2-nistp384");
                push(b"nistp384");
                push(key.to_encoded_point(false).as_bytes());
            }
        }
        blob
    }

    pub fn algorithm(&self) -> IdentitySignatureAlgorithm {
        match self {
            Self::Ed25519(_) => IdentitySignatureAlgorithm::Ed25519,
            Self::EcdsaP384Sha384(_) => IdentitySignatureAlgorithm::EcdsaP384Sha384,
        }
    }

    /// Canonical public-key bytes for the authenticated identity.
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::Ed25519(key) => key.to_bytes().to_vec(),
            Self::EcdsaP384Sha384(key) => key.to_encoded_point(false).as_bytes().to_vec(),
        }
    }

    /// Parse the canonical public-key representation for the specified
    /// algorithm. P-384 uses only the uncompressed SEC1 representation.
    pub fn from_bytes(algorithm: IdentitySignatureAlgorithm, bytes: &[u8]) -> Option<Self> {
        match algorithm {
            IdentitySignatureAlgorithm::Ed25519 => {
                let bytes = bytes.try_into().ok()?;
                ed25519_dalek::VerifyingKey::from_bytes(bytes)
                    .ok()
                    .map(Self::Ed25519)
            }
            IdentitySignatureAlgorithm::EcdsaP384Sha384 => {
                if bytes.len() != 97 || bytes[0] != 0x04 {
                    return None;
                }
                p384::ecdsa::VerifyingKey::from_sec1_bytes(bytes)
                    .ok()
                    .map(Self::EcdsaP384Sha384)
            }
        }
    }

    /// Verify the exact message bytes. P-384 uses a fixed-width 96-byte
    /// signature (r || s), matching the WebCrypto representation.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::Ed25519(key) => ed25519_dalek::Signature::from_slice(signature)
                .is_ok_and(|sig| key.verify_strict(message, &sig).is_ok()),
            Self::EcdsaP384Sha384(key) => p384::ecdsa::Signature::from_slice(signature)
                .is_ok_and(|sig| key.verify(message, &sig).is_ok()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p384::ecdsa::{Signature, SigningKey, signature::Signer};

    #[derive(serde::Deserialize)]
    struct TestVector<'a> {
        public_key: &'a str,
        message: &'a str,
        webcrypto_signature: &'a str,
        der_signature: &'a str,
        rustcrypto_signature: &'a str,
    }

    fn vector() -> TestVector<'static> {
        serde_json::from_str(include_str!("identity_signature_test_vector.json")).unwrap()
    }

    #[test]
    fn p384_verifies_webcrypto_signatures() {
        let vector = vector();
        let bytes = hex::decode(vector.public_key).unwrap();
        let message = hex::decode(vector.message).unwrap();
        let signature = hex::decode(vector.webcrypto_signature).unwrap();
        let key =
            IdentityPublicKey::from_bytes(IdentitySignatureAlgorithm::EcdsaP384Sha384, &bytes)
                .unwrap();

        assert!(key.verify(&message, &signature));
        assert!(!key.verify(b"different message", &signature));
        assert!(!key.verify(&message, &hex::decode(vector.der_signature).unwrap()));
        assert!(!key.verify(&message, &[0; 96]));
        assert!(
            IdentityPublicKey::from_bytes(IdentitySignatureAlgorithm::Ed25519, &bytes).is_none()
        );
    }

    #[test]
    fn p384_rejects_noncanonical_or_invalid_points() {
        let bytes = hex::decode(vector().public_key).unwrap();
        let algorithm = IdentitySignatureAlgorithm::EcdsaP384Sha384;
        assert!(IdentityPublicKey::from_bytes(algorithm, &bytes[..96]).is_none());
        let mut compressed = bytes[..49].to_vec();
        compressed[0] = 0x02 | (bytes[96] & 1);
        assert!(IdentityPublicKey::from_bytes(algorithm, &compressed).is_none());
        let mut invalid = [0xff; 97];
        invalid[0] = 0x04;
        assert!(IdentityPublicKey::from_bytes(algorithm, &invalid).is_none());
    }

    #[test]
    fn p384_rustcrypto_signature_matches_interop_vector() {
        let vector = vector();
        let message = hex::decode(vector.message).unwrap();
        let signing = SigningKey::from_slice(&[0x42; 48]).unwrap();
        assert_eq!(
            hex::encode(signing.verifying_key().to_encoded_point(false).as_bytes()),
            vector.public_key
        );
        let signature: Signature = signing.sign(&message);
        assert_eq!(
            hex::encode(signature.to_bytes()),
            vector.rustcrypto_signature
        );
    }
}
