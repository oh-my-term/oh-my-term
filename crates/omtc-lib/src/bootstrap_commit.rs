//! Persistent first-install Bootstrap Commit and its identity-bound proof.

use omt_common::identity_signature::IdentitySignatureAlgorithm;
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

const FINGERPRINT_DOMAIN: &[u8] = b"omt-bootstrap-fingerprint-v1";

pub fn bootstrap_commit_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(home).join(".omt").join("bootstrap-commit")
}

pub fn bootstrap_commit_path_for(algorithm: IdentitySignatureAlgorithm) -> PathBuf {
    let legacy = bootstrap_commit_path();
    match algorithm {
        IdentitySignatureAlgorithm::Ed25519 => legacy,
        IdentitySignatureAlgorithm::EcdsaP384Sha384 => {
            legacy.with_file_name("bootstrap-commit.p384")
        }
    }
}

pub fn parse_bootstrap_commit(raw: &str) -> Result<[u8; 8], String> {
    let value = raw.trim();
    if value.len() != 16 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("device fingerprint must be exactly 16 hex characters".to_string());
    }
    let mut commit = [0u8; 8];
    for (index, byte) in commit.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|error| format!("invalid device fingerprint: {error}"))?;
    }
    Ok(commit)
}

pub fn read_bootstrap_commit(path: &Path) -> Result<Option<[u8; 8]>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => parse_bootstrap_commit(&raw).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

pub fn create_bootstrap_commit(pubkey_raw: &[u8]) -> [u8; 8] {
    // Preserve the historic value shape: SHA-256(pubkey || random nonce)[0..8].
    let mut nonce = [0u8; 16];
    OsRng
        .try_fill_bytes(&mut nonce)
        .expect("operating-system RNG unavailable");
    let mut hasher = Sha256::new();
    hasher.update(pubkey_raw);
    hasher.update(nonce);
    let digest = hasher.finalize();
    let mut commit = [0u8; 8];
    commit.copy_from_slice(&digest[..8]);
    commit
}

pub fn write_bootstrap_commit(path: &Path, commit: &[u8; 8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    #[cfg(not(unix))]
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    writeln!(file, "{}", hex::encode(commit))
}

pub fn load_or_create_bootstrap_commit(
    path: &Path,
    pubkey_raw: &[u8],
    rotate: bool,
) -> Result<[u8; 8], String> {
    if !rotate && let Some(commit) = read_bootstrap_commit(path)? {
        return Ok(commit);
    }
    let commit = create_bootstrap_commit(pubkey_raw);
    write_bootstrap_commit(path, &commit)
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    Ok(commit)
}

/// Full fingerprint independently computed by omtc and omta.
pub fn bootstrap_fingerprint(pubkey_raw: &[u8; 32], commit: &[u8; 8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    hasher.update(pubkey_raw);
    hasher.update(commit);
    hasher.finalize().into()
}

pub fn versioned_bootstrap_fingerprint(
    algorithm: IdentitySignatureAlgorithm,
    pubkey_raw: &[u8],
    commit: &[u8; 8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"omt-terminal-bootstrap-v2");
    hasher.update([algorithm.wire_id() as u8]);
    hasher.update(pubkey_raw);
    hasher.update(commit);
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn existing_commit_is_preserved_until_explicit_rotation() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("bootstrap-commit");
        write_bootstrap_commit(&path, &[7u8; 8]).unwrap();
        let loaded = load_or_create_bootstrap_commit(&path, &[1u8; 32], false).unwrap();
        assert_eq!(loaded, [7u8; 8]);
        let rotated = load_or_create_bootstrap_commit(&path, &[1u8; 32], true).unwrap();
        assert_ne!(rotated, [7u8; 8]);
    }

    #[test]
    fn fingerprint_binds_both_identity_and_commit() {
        let baseline = bootstrap_fingerprint(&[1u8; 32], &[2u8; 8]);
        assert_ne!(baseline, bootstrap_fingerprint(&[3u8; 32], &[2u8; 8]));
        assert_ne!(baseline, bootstrap_fingerprint(&[1u8; 32], &[4u8; 8]));
    }

    #[test]
    fn fingerprint_matches_cross_stack_vector() {
        let pubkey = std::array::from_fn(|index| index as u8);
        let fingerprint = bootstrap_fingerprint(&pubkey, &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(
            hex::encode(fingerprint),
            "36783b21684fbfb4db380bdf10d7e86a4824945c547833bfc5eff505b971ad9b"
        );
    }

    #[test]
    fn parse_requires_all_sixteen_hex_characters() {
        assert_eq!(
            parse_bootstrap_commit("0001020304050607\n").unwrap(),
            [0, 1, 2, 3, 4, 5, 6, 7]
        );
        assert!(parse_bootstrap_commit("1234").is_err());
        assert!(parse_bootstrap_commit("gggggggggggggggg").is_err());
    }
}
