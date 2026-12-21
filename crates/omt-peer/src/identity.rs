//! Per-instance Ed25519 peer identity.
//!
//! This key is deliberately independent from the SSH identities used for omts
//! authentication (which may be shared across devices) and from the omtc device
//! key. The private key never leaves the native layer.

use crate::domains::{sha256, DOMAIN_PEER_FP, DOMAIN_PEER_ID};
use crate::{PeerError, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::SigningKey;
use std::path::Path;

pub const PUBKEY_LEN: usize = 32;

#[derive(Clone)]
pub struct PeerIdentity {
    signing_key: SigningKey,
}

impl std::fmt::Debug for PeerIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerIdentity")
            .field("peer_id", &self.peer_id())
            .finish_non_exhaustive()
    }
}

impl PeerIdentity {
    pub fn generate() -> Result<Self> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| PeerError::Other(format!("entropy: {e}")))?;
        Ok(Self {
            signing_key: SigningKey::from_bytes(&seed),
        })
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    pub fn seed(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    pub fn public_key(&self) -> [u8; PUBKEY_LEN] {
        self.signing_key.verifying_key().to_bytes()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        use ed25519_dalek::Signer;
        self.signing_key.sign(message).to_bytes()
    }

    /// Routing index only: 22 base64url chars. Security comparisons always
    /// use the full 32-byte public key.
    pub fn peer_id(&self) -> String {
        peer_id_for(&self.public_key())
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint_for(&self.public_key())
    }

    /// Load a persisted identity, creating it with `0600` permissions on first
    /// use. A malformed file is an error (never silently replaced: replacing
    /// the key would invalidate every pairing).
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8(bytes)
                    .map_err(|_| PeerError::Other("peer identity file is not UTF-8".into()))?;
                let value: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|e| PeerError::Other(format!("peer identity file is corrupt: {e}")))?;
                let encoded = value
                    .get("seed_b64")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| PeerError::Other("peer identity file has no seed".into()))?;
                let seed = URL_SAFE_NO_PAD
                    .decode(encoded)
                    .map_err(|_| PeerError::Other("peer identity seed is not base64".into()))?;
                let seed: [u8; 32] = seed
                    .try_into()
                    .map_err(|_| PeerError::Other("peer identity seed has the wrong length".into()))?;
                Ok(Self::from_seed(seed))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let identity = Self::generate()?;
                identity.persist(path)?;
                Ok(identity)
            }
            Err(error) => Err(PeerError::Io(error)),
        }
    }

    pub fn persist(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // A private key under a group/world-readable directory is
                // not private: refusing to continue is safer than ignoring.
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        let payload = serde_json::json!({
            "schema": 1,
            "seed_b64": URL_SAFE_NO_PAD.encode(self.seed()),
        });
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|e| PeerError::Other(format!("encode peer identity: {e}")))?;
        let temp = path.with_extension("json.tmp");
        // The seed must never exist on disk with looser permissions, even for
        // the instant between write and chmod: create it 0600 from the start
        // (and refuse to follow a planted symlink).
        let _ = std::fs::remove_file(&temp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&temp)?;
        use std::io::Write as _;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    }
}

pub fn peer_id_for(public_key: &[u8; PUBKEY_LEN]) -> String {
    let digest = sha256(&[DOMAIN_PEER_ID, public_key]);
    URL_SAFE_NO_PAD.encode(&digest[..16])
}

pub fn fingerprint_for(public_key: &[u8; PUBKEY_LEN]) -> [u8; 32] {
    sha256(&[DOMAIN_PEER_FP, public_key])
}

/// Uppercase grouped hex display for the first 16 fingerprint bytes.
pub fn fingerprint_short(fingerprint: &[u8; 32]) -> String {
    let mut out = String::new();
    for (index, byte) in fingerprint[..16].iter().enumerate() {
        if index > 0 && index % 2 == 0 {
            out.push(' ');
        }
        out.push_str(&format!("{byte:02X}"));
    }
    out
}

pub fn fingerprint_full(fingerprint: &[u8; 32]) -> String {
    fingerprint
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect()
}

/// QR/text payload shown by the native fingerprint panel.
/// Default native display format: all 32 bytes (64 uppercase hex), grouped
/// by 4 characters, 8 groups per line and two lines total. This is the
/// fingerprint the pairing confirmation and the "my fingerprint" panel must
/// show in full (design §3.4.1 P0-1).
pub fn fingerprint_full_grouped(fingerprint: &[u8; 32]) -> String {
    let mut groups = Vec::with_capacity(16);
    for byte in fingerprint {
        groups.push(format!("{byte:02X}"));
    }
    // 2 bytes per space-separated group => 16 groups; 8 groups per line.
    groups
        .chunks(2)
        .map(|pair| pair.concat())
        .collect::<Vec<_>>()
        .chunks(8)
        .map(|line| line.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn fingerprint_uri(public_key: &[u8; PUBKEY_LEN]) -> String {
    format!("omt-peer-fp:v1:{}", URL_SAFE_NO_PAD.encode(public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_fingerprint_shows_all_32_bytes_on_two_lines() {
        let mut bytes = [0u8; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let grouped = fingerprint_full_grouped(&bytes);
        let lines: Vec<&str> = grouped.split('\n').collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            assert_eq!(line.len(), 39); // 8 groups of 4 hex + 7 spaces
        }
        assert!(grouped.starts_with("0001 0203 0405 0607 0809 0A0B 0C0D 0E0F"));
        assert!(grouped.ends_with("1C1D 1E1F"));
    }

    #[test]
    fn identity_persists_and_derives_stable_ids() {
        let dir = std::env::temp_dir().join(format!(
            "omt-peer-identity-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("peer.json");
        let first = PeerIdentity::load_or_create(&path).unwrap();
        let second = PeerIdentity::load_or_create(&path).unwrap();
        assert_eq!(first.public_key(), second.public_key());
        assert_eq!(first.peer_id(), second.peer_id());
        assert_eq!(first.peer_id().len(), 22);
        assert_eq!(first.fingerprint(), fingerprint_for(&first.public_key()));
        assert!(fingerprint_uri(&first.public_key()).starts_with("omt-peer-fp:v1:"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_identity_is_never_replaced() {
        let dir = std::env::temp_dir().join(format!(
            "omt-peer-identity-corrupt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("peer.json");
        std::fs::write(&path, b"not json").unwrap();
        assert!(PeerIdentity::load_or_create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not json");
        std::fs::remove_dir_all(&dir).ok();
    }
}
