//! SSH key discovery and authorized_keys cache.

use fs2::FileExt;
use omt_common::identity_signature::IdentityPublicKey;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use ssh_key::public::{EcdsaPublicKey, Ed25519PublicKey, KeyData};
use ssh_key::{Fingerprint, HashAlg, PrivateKey, PublicKey};
use thiserror::Error;

/// Error type for SSH key operations.
#[derive(Debug, Error)]
pub enum SshKeyError {
    #[error("no usable SSH key found. Tried: {tried:?}. Skipped (encrypted): {skipped:?}")]
    NoKeyFound {
        tried: Vec<PathBuf>,
        skipped: Vec<PathBuf>,
    },
    #[error("failed to read key {path}: {source}")]
    ReadError {
        path: PathBuf,
        source: ssh_key::Error,
    },
}

/// Returns the `~/.ssh` directory path, using `$HOME` (or `$USERPROFILE` on Windows).
pub fn home_ssh_dir() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(home).join(".ssh")
}

/// Discover a usable SSH private key.
///
/// If `identity_override` is provided, only that file is tried (error if missing or unreadable).
/// Otherwise the default candidates `~/.ssh/id_ed25519`, `~/.ssh/id_ecdsa`, `~/.ssh/id_rsa` are
/// tried in order; the first that exists and parses without a passphrase wins.
/// Passphrase-protected keys (which the `ssh-key` crate surfaces as `is_encrypted()`) are skipped.
pub fn discover_identity_key(identity_override: Option<&Path>) -> Result<PrivateKey, SshKeyError> {
    if let Some(path) = identity_override {
        return PrivateKey::read_openssh_file(path).map_err(|source| SshKeyError::ReadError {
            path: path.to_path_buf(),
            source,
        });
    }

    let ssh_dir = home_ssh_dir();
    let candidates = [
        ssh_dir.join("id_ed25519"),
        ssh_dir.join("id_ecdsa"),
        ssh_dir.join("id_rsa"),
    ];

    let mut tried: Vec<PathBuf> = Vec::new();
    let mut skipped: Vec<PathBuf> = Vec::new();

    for path in &candidates {
        if !path.exists() {
            continue;
        }
        tried.push(path.clone());
        match PrivateKey::read_openssh_file(path) {
            Ok(key) if key.is_encrypted() => {
                skipped.push(path.clone());
            }
            Ok(key) => return Ok(key),
            Err(_) => {
                // Failed to parse (could be corrupted); skip and try next
            }
        }
    }

    Err(SshKeyError::NoKeyFound { tried, skipped })
}

/// Return the raw Ed25519 public key carried by an SSH private key.
///
/// `omtc init` uses this after the same discovery path as `omtc terminal`, so
/// the displayed trust code describes the key sent in `AUTH_REPLY.pubkey_raw`.
pub fn ed25519_pubkey_raw(identity_key: &PrivateKey) -> Option<[u8; 32]> {
    match identity_key.public_key().key_data() {
        KeyData::Ed25519(key) => Some(key.0),
        _ => None,
    }
}

pub(crate) fn connection_key_fingerprint(key: &IdentityPublicKey) -> Fingerprint {
    let key_data = match key {
        IdentityPublicKey::Ed25519(key) => KeyData::Ed25519(Ed25519PublicKey(key.to_bytes())),
        IdentityPublicKey::EcdsaP384Sha384(key) => {
            KeyData::Ecdsa(EcdsaPublicKey::NistP384(key.to_encoded_point(false)))
        }
    };
    PublicKey::new(key_data, "").fingerprint(HashAlg::Sha256)
}

/// Whether a key is still listed in `authorized_keys`, for REVOCATION
/// decisions (issue #16 W3-03 / W6-03). Deliberately three-valued: a file
/// that cannot be read right now — an editor's atomic replace leaves it
/// missing for a moment — must never read as "revoked".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAuthorization {
    /// The file was read and lists the key.
    Listed,
    /// The file was read and does NOT list the key.
    Revoked,
    /// The file could not be read on the last (re)load. Nothing may be
    /// revoked on this answer; the question is asked again next time.
    Unverifiable,
}

/// Allow a short window for an editor or atomic replacement to restore
/// the file. Existing SSH-key grants must eventually be revalidated.
const AUTHORIZED_KEYS_READ_GRACE: Duration = Duration::from_secs(30);

/// A cache for `~/.ssh/authorized_keys` (or any authorized-keys file) that watches the file's
/// mtime and reloads it automatically when changed.
pub struct AuthorizedKeysCache {
    path: PathBuf,
    initialized: bool,
    last_mtime: Option<SystemTime>,
    last_len: Option<u64>,
    fingerprints: Vec<Fingerprint>,
    /// Whether the last reload actually read the file. `false` means the
    /// fingerprint list is not evidence of anything — see
    /// [`KeyAuthorization::Unverifiable`].
    loaded: bool,
    unavailable_since: Option<Instant>,
}

impl AuthorizedKeysCache {
    /// Create an empty cache pointing at `path`.  The file is not read until `check` is first
    /// called.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            initialized: false,
            last_mtime: None,
            last_len: None,
            fingerprints: Vec::new(),
            loaded: false,
            unavailable_since: None,
        }
    }

    /// The watched authorized-keys file (for writers that append keys,
    /// e.g. the omtc passwd register path, gitea#9).
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Check whether `fingerprint` is in the authorized-keys file.
    ///
    /// Compares the file's current metadata to the cached metadata; if mtime or
    /// length differs (or this is the first call) the file is re-read and
    /// re-parsed. If the file is missing or any line fails to parse the error
    /// is logged as a warning and that entry is silently ignored.
    ///
    /// A reload whose READ failed is retried on every call for as long as the
    /// path exists (issue #16, codex round 1): getting read access back — or a
    /// transient sharing violation going away — changes neither mtime nor
    /// length, so without this the last good/bad answer would be frozen until
    /// some unrelated metadata change or a restart.
    pub fn check(&mut self, fingerprint: &Fingerprint) -> bool {
        let current_meta = std::fs::metadata(&self.path).ok();
        let current_mtime = current_meta.as_ref().and_then(|m| m.modified().ok());
        let current_len = current_meta.as_ref().map(|m| m.len());

        let needs_reload = !self.initialized
            || current_mtime != self.last_mtime
            || current_len != self.last_len
            || (!self.loaded && current_meta.is_some());

        if needs_reload {
            self.reload(current_mtime, current_len);
        }

        self.fingerprints.contains(fingerprint)
    }

    /// Check whether a raw 32-byte Ed25519 public key is listed in
    /// `authorized_keys`.
    pub fn check_ed25519_raw(&mut self, pubkey: &[u8; 32]) -> bool {
        let public_key = PublicKey::new(KeyData::Ed25519(Ed25519PublicKey(*pubkey)), "");
        self.check(&public_key.fingerprint(HashAlg::Sha256))
    }

    /// Three-valued form of [`Self::check_ed25519_raw`] for revocation
    /// decisions. Report revocation after a successful read without the key,
    /// or when the file remains unavailable beyond the read grace period.
    pub fn authorization_of_ed25519(&mut self, pubkey: &[u8; 32]) -> KeyAuthorization {
        let public_key = PublicKey::new(KeyData::Ed25519(Ed25519PublicKey(*pubkey)), "");
        self.authorization_of_fingerprint(&public_key.fingerprint(HashAlg::Sha256))
    }

    pub(crate) fn authorization_of_fingerprint(
        &mut self,
        fingerprint: &Fingerprint,
    ) -> KeyAuthorization {
        if self.check(fingerprint) {
            KeyAuthorization::Listed
        } else if self.loaded {
            KeyAuthorization::Revoked
        } else {
            let unavailable_since = self.unavailable_since.get_or_insert_with(Instant::now);
            if unavailable_since.elapsed() >= AUTHORIZED_KEYS_READ_GRACE {
                KeyAuthorization::Revoked
            } else {
                KeyAuthorization::Unverifiable
            }
        }
    }

    /// Number of trusted fingerprints currently cached.
    pub fn len(&self) -> usize {
        self.fingerprints.len()
    }

    /// Returns `true` if the cache is empty (no trusted keys loaded).
    pub fn is_empty(&self) -> bool {
        self.fingerprints.is_empty()
    }

    /// Re-read and re-parse the authorized-keys file.
    fn reload(&mut self, current_mtime: Option<SystemTime>, current_len: Option<u64>) {
        self.initialized = true;
        self.last_mtime = current_mtime;
        self.last_len = current_len;
        self.fingerprints.clear();
        self.loaded = false;

        let content = match std::fs::read_to_string(&self.path) {
            Ok(c) => c,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("authorized_keys: failed to read {:?}: {}", self.path, e);
                }
                return;
            }
        };
        self.loaded = true;
        self.unavailable_since = None;

        for (lineno, line) in content.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match PublicKey::from_openssh(line) {
                Ok(pubkey) => {
                    self.fingerprints.push(pubkey.fingerprint(HashAlg::Sha256));
                }
                Err(e) => {
                    tracing::warn!(
                        "authorized_keys: unparseable key at {:?}:{}: {}",
                        self.path,
                        lineno + 1,
                        e
                    );
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedKeyAppendOutcome {
    pub already_present: bool,
    pub fingerprint: String,
    pub warning: Option<String>,
}

#[derive(Debug, Error)]
pub enum AuthorizedKeyAppendError {
    #[error(transparent)]
    Canonical(#[from] omt_common::authorize_pubkey_intent::AuthorizePubkeyIntentError),
    #[error("io at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

fn io_err(path: &Path, source: std::io::Error) -> AuthorizedKeyAppendError {
    AuthorizedKeyAppendError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn authorized_key_fingerprint(line: &str) -> Option<Fingerprint> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let entry = trimmed.parse::<ssh_key::authorized_keys::Entry>().ok()?;
    Some(entry.public_key().fingerprint(HashAlg::Sha256))
}

#[cfg(unix)]
fn set_private_mode(path: &Path, mode: u32) -> Result<(), AuthorizedKeyAppendError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| io_err(path, e))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_private_mode(_path: &Path, _mode: u32) -> Result<(), AuthorizedKeyAppendError> {
    Ok(())
}

#[cfg(unix)]
fn create_ssh_dir_all(ssh_dir: &Path) -> Result<(), AuthorizedKeyAppendError> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(ssh_dir)
        .map_err(|e| io_err(ssh_dir, e))
}

#[cfg(not(unix))]
fn create_ssh_dir_all(ssh_dir: &Path) -> Result<(), AuthorizedKeyAppendError> {
    std::fs::create_dir_all(ssh_dir).map_err(|e| io_err(ssh_dir, e))
}

#[cfg(unix)]
fn open_authorized_keys_file(
    authorized_keys_path: &Path,
) -> Result<(File, bool), AuthorizedKeyAppendError> {
    use std::os::unix::fs::OpenOptionsExt;
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(authorized_keys_path)
    {
        Ok(file) => Ok((file, true)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => OpenOptions::new()
            .read(true)
            .write(true)
            .open(authorized_keys_path)
            .map(|file| (file, false))
            .map_err(|e| io_err(authorized_keys_path, e)),
        Err(e) => Err(io_err(authorized_keys_path, e)),
    }
}

#[cfg(not(unix))]
fn open_authorized_keys_file(
    authorized_keys_path: &Path,
) -> Result<(File, bool), AuthorizedKeyAppendError> {
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(authorized_keys_path)
    {
        Ok(file) => Ok((file, true)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => OpenOptions::new()
            .read(true)
            .write(true)
            .open(authorized_keys_path)
            .map(|file| (file, false))
            .map_err(|e| io_err(authorized_keys_path, e)),
        Err(e) => Err(io_err(authorized_keys_path, e)),
    }
}

#[cfg(unix)]
fn permission_warning(ssh_dir: &Path, ak_path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let dir_mode = std::fs::metadata(ssh_dir).ok()?.permissions().mode() & 0o777;
    let file_mode = std::fs::metadata(ak_path).ok()?.permissions().mode() & 0o777;
    let mut parts = Vec::new();
    if dir_mode & 0o077 != 0 {
        parts.push(format!("~/.ssh mode is {dir_mode:o}, expected 700"));
    }
    if file_mode & 0o077 != 0 {
        parts.push(format!(
            "authorized_keys mode is {file_mode:o}, expected 600"
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}

#[cfg(not(unix))]
fn permission_warning(_ssh_dir: &Path, _ak_path: &Path) -> Option<String> {
    None
}

pub fn append_authorized_ed25519_key(
    authorized_keys_path: &Path,
    pubkey_line: &str,
) -> Result<AuthorizedKeyAppendOutcome, AuthorizedKeyAppendError> {
    if pubkey_line.split_whitespace().next() == Some("ecdsa-sha2-nistp384") {
        return Err(
            omt_common::authorize_pubkey_intent::AuthorizePubkeyIntentError::NotEd25519.into(),
        );
    }
    append_authorized_key(authorized_keys_path, pubkey_line)
}

pub fn append_authorized_key(
    authorized_keys_path: &Path,
    pubkey_line: &str,
) -> Result<AuthorizedKeyAppendOutcome, AuthorizedKeyAppendError> {
    let canonical =
        omt_common::authorize_pubkey_intent::canonicalize_authorize_pubkey(pubkey_line)?;
    let parsed = PublicKey::from_openssh(&canonical).map_err(|e| {
        AuthorizedKeyAppendError::Canonical(
            omt_common::authorize_pubkey_intent::AuthorizePubkeyIntentError::BadPublicKey(
                e.to_string(),
            ),
        )
    })?;
    let target_fingerprint = parsed.fingerprint(HashAlg::Sha256);
    let fingerprint = target_fingerprint.to_string();

    let ssh_dir = authorized_keys_path
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let ssh_dir_created = !ssh_dir.exists();
    create_ssh_dir_all(ssh_dir)?;
    if ssh_dir_created {
        set_private_mode(ssh_dir, 0o700)?;
    }

    let (mut file, ak_created) = open_authorized_keys_file(authorized_keys_path)?;
    if ak_created {
        set_private_mode(authorized_keys_path, 0o600)?;
    }

    file.lock_exclusive()
        .map_err(|e| io_err(authorized_keys_path, e))?;
    let result = (|| {
        file.seek(SeekFrom::Start(0))
            .map_err(|e| io_err(authorized_keys_path, e))?;
        let mut content = String::new();
        file.read_to_string(&mut content)
            .map_err(|e| io_err(authorized_keys_path, e))?;
        let already_present = content
            .lines()
            .filter_map(authorized_key_fingerprint)
            .any(|entry_fingerprint| entry_fingerprint == target_fingerprint);
        if already_present {
            return Ok(AuthorizedKeyAppendOutcome {
                already_present: true,
                fingerprint,
                warning: permission_warning(ssh_dir, authorized_keys_path),
            });
        }
        file.seek(SeekFrom::End(0))
            .map_err(|e| io_err(authorized_keys_path, e))?;
        if !content.is_empty() && !content.ends_with('\n') {
            file.write_all(b"\n")
                .map_err(|e| io_err(authorized_keys_path, e))?;
        }
        // Preserve a user-supplied comment (the pasted key's origin tag) verbatim so each
        // authorized_keys entry identifies where it came from. Synthesize a tag only when the
        // caller passed a bare canonical key with no comment.
        let comment: String = pubkey_line
            .split_whitespace()
            .skip(2)
            .collect::<Vec<_>>()
            .join(" ");
        let fp_prefix: String = fingerprint.chars().take(24).collect();
        let line = if comment.is_empty() {
            format!("{canonical} omt-authorized {fp_prefix}")
        } else {
            format!("{canonical} {comment}")
        };
        writeln!(file, "{line}").map_err(|e| io_err(authorized_keys_path, e))?;
        file.sync_all()
            .map_err(|e| io_err(authorized_keys_path, e))?;
        Ok(AuthorizedKeyAppendOutcome {
            already_present: false,
            fingerprint,
            warning: permission_warning(ssh_dir, authorized_keys_path),
        })
    })();
    let _ = file.unlock();
    result
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_key::{
        LineEnding,
        private::{Ed25519Keypair, KeypairData},
    };
    use tempfile::TempDir;

    #[cfg(unix)]
    fn set_file_mtime(path: &Path, mtime: SystemTime) {
        let times = std::fs::FileTimes::new().set_modified(mtime);
        std::fs::File::open(path)
            .expect("open for set_times")
            .set_times(times)
            .expect("set_modified");
    }

    /// Generate a fresh Ed25519 `PrivateKey` using the `ed25519` feature of the ssh-key crate.
    fn make_ed25519_key() -> PrivateKey {
        use rand_core::OsRng;
        let keypair = Ed25519Keypair::random(&mut OsRng);
        PrivateKey::new(KeypairData::Ed25519(keypair), "test").expect("create key")
    }

    /// Write a private key to `<dir>/id_ed25519` and return the path.
    fn write_key(dir: &Path, key: &PrivateKey) -> PathBuf {
        let path = dir.join("id_ed25519");
        key.write_openssh_file(&path, LineEnding::LF)
            .expect("write key");
        path
    }

    // ── Task 2: key discovery ──────────────────────────────────────────────

    #[test]
    fn discover_with_override() {
        let tmp = TempDir::new().unwrap();
        let key = make_ed25519_key();
        let path = write_key(tmp.path(), &key);

        let loaded = discover_identity_key(Some(&path)).expect("should load");
        assert_eq!(
            loaded.public_key().fingerprint(HashAlg::Sha256),
            key.public_key().fingerprint(HashAlg::Sha256)
        );
    }

    #[test]
    fn discover_override_missing_file() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("nonexistent_key");
        let result = discover_identity_key(Some(&missing));
        assert!(matches!(result, Err(SshKeyError::ReadError { .. })));
    }

    #[test]
    fn discover_default_finds_ed25519() {
        let tmp = TempDir::new().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();

        let key = make_ed25519_key();
        key.write_openssh_file(&ssh_dir.join("id_ed25519"), LineEnding::LF)
            .unwrap();

        // Temporarily override HOME so home_ssh_dir() points to tmp
        temp_env::with_var("HOME", Some(tmp.path().to_str().unwrap()), || {
            let loaded = discover_identity_key(None).expect("should find ed25519 key");
            assert_eq!(
                loaded.public_key().fingerprint(HashAlg::Sha256),
                key.public_key().fingerprint(HashAlg::Sha256)
            );
            assert_eq!(
                ed25519_pubkey_raw(&loaded),
                ed25519_pubkey_raw(&key),
                "trust-code input must be the discovered runtime identity"
            );
        });
    }

    #[test]
    fn discover_default_no_keys() {
        let tmp = TempDir::new().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();

        temp_env::with_var("HOME", Some(tmp.path().to_str().unwrap()), || {
            let result = discover_identity_key(None);
            assert!(matches!(result, Err(SshKeyError::NoKeyFound { .. })));
        });
    }

    // ── Task 3: AuthorizedKeysCache ───────────────────────────────────────

    #[test]
    fn authorized_keys_missing_file() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("authorized_keys");
        let mut cache = AuthorizedKeysCache::new(path);

        let key = make_ed25519_key();
        let fp = key.public_key().fingerprint(HashAlg::Sha256);

        // Missing file → all keys rejected
        assert!(!cache.check(&fp));
        assert!(cache.is_empty());
    }

    #[test]
    fn authorized_keys_load_and_check() {
        let tmp = TempDir::new().unwrap();
        let auth_keys_path = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();

        // Write the public key in OpenSSH format
        let pubkey_line = key.public_key().to_openssh().expect("encode pubkey");
        std::fs::write(&auth_keys_path, pubkey_line + "\n").unwrap();

        let mut cache = AuthorizedKeysCache::new(auth_keys_path);
        let fp = key.public_key().fingerprint(HashAlg::Sha256);

        assert!(cache.check(&fp), "known key should be trusted");

        // A different key should not be trusted
        let other = make_ed25519_key();
        let other_fp = other.public_key().fingerprint(HashAlg::Sha256);
        assert!(!cache.check(&other_fp), "unknown key should be rejected");
    }

    #[test]
    fn authorized_keys_check_ed25519_raw() {
        let tmp = TempDir::new().unwrap();
        let auth_keys_path = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key();
        std::fs::write(&auth_keys_path, pubkey.to_openssh().unwrap()).unwrap();

        let raw = match pubkey.key_data() {
            KeyData::Ed25519(pk) => pk.0,
            _ => panic!("test key must be ed25519"),
        };

        let mut cache = AuthorizedKeysCache::new(auth_keys_path);
        assert!(cache.check_ed25519_raw(&raw));
        assert!(!cache.check_ed25519_raw(&[0x42; 32]));
    }

    #[test]
    fn authorized_keys_mtime_reload() {
        let tmp = TempDir::new().unwrap();
        let auth_keys_path = tmp.path().join("authorized_keys");

        // Start with an empty file
        std::fs::write(&auth_keys_path, "").unwrap();
        let mut cache = AuthorizedKeysCache::new(auth_keys_path.clone());
        let key = make_ed25519_key();
        let fp = key.public_key().fingerprint(HashAlg::Sha256);

        // First check: empty file → not found
        assert!(!cache.check(&fp));
        assert!(cache.is_empty());

        // Wait for the filesystem to advance the mtime by at least 1 second
        std::thread::sleep(std::time::Duration::from_millis(1100));

        // Now write the key
        let pubkey_line = key.public_key().to_openssh().expect("encode pubkey");
        std::fs::write(&auth_keys_path, pubkey_line + "\n").unwrap();

        // Second check: cache should detect mtime change and reload
        assert!(cache.check(&fp), "cache should reload and find the key");
    }

    #[cfg(unix)]
    #[test]
    fn authorized_keys_reloads_when_length_changes_without_mtime_change() {
        let tmp = TempDir::new().unwrap();
        let auth_keys_path = tmp.path().join("authorized_keys");

        std::fs::write(&auth_keys_path, "").unwrap();
        let original_mtime = std::fs::metadata(&auth_keys_path)
            .unwrap()
            .modified()
            .unwrap();

        let mut cache = AuthorizedKeysCache::new(auth_keys_path.clone());
        let key = make_ed25519_key();
        let fp = key.public_key().fingerprint(HashAlg::Sha256);

        assert!(!cache.check(&fp));
        assert!(cache.is_empty());

        let pubkey_line = key.public_key().to_openssh().expect("encode pubkey");
        std::fs::write(&auth_keys_path, pubkey_line + "\n").unwrap();
        set_file_mtime(&auth_keys_path, original_mtime);

        assert!(
            cache.check(&fp),
            "cache should reload when file length changes even if mtime is unchanged"
        );
    }

    /// issue #16 W3-03 / W6-03: a key that left the file is `Revoked`; a
    /// file that cannot be read right now (an editor's atomic replace
    /// leaves it missing for a moment) is `Unverifiable` and must never
    /// read as a revocation.
    #[test]
    fn authorization_of_distinguishes_revoked_from_unreadable() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let raw = ed25519_pubkey_raw(&key).expect("ed25519 key");
        let pubkey_line = key.public_key().to_openssh().expect("encode pubkey");

        std::fs::write(&path, format!("{pubkey_line}\n")).unwrap();
        let mut cache = AuthorizedKeysCache::new(path.clone());
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Listed
        );

        // The file vanishes for a moment (rename-based atomic replace).
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Unverifiable,
            "a missing file is not evidence that the key was revoked"
        );

        // It comes back without the key: now it is.
        std::fs::write(&path, "# emptied by the owner\n").unwrap();
        assert_eq!(cache.authorization_of_ed25519(&raw), KeyAuthorization::Revoked);

        // And back with the key.
        cache.unavailable_since = Some(Instant::now() - AUTHORIZED_KEYS_READ_GRACE);
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Revoked
        );

        std::fs::write(&path, format!("{pubkey_line}\n")).unwrap();
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Listed
        );
    }

    /// issue #16, codex round 1: a reload that could stat the file but
    /// failed to READ it (permissions, a sharing violation) must be retried
    /// even though mtime and length did not change — getting read access
    /// back normally changes neither. Otherwise the key stayed
    /// `Unverifiable` (and its sessions kept rekeying) until some unrelated
    /// metadata change or a restart, although the file had long been
    /// readable and no longer listed it.
    #[cfg(unix)]
    #[test]
    fn authorization_of_retries_a_failed_read_once_the_file_is_readable_again() {
        use std::os::unix::fs::PermissionsExt as _;
        // root reads through any mode bits: the unreadable phase would not happen.
        if unsafe { libc::getuid() } == 0 {
            eprintln!("skipping: root ignores file modes");
            return;
        }

        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let raw = ed25519_pubkey_raw(&key).expect("ed25519 key");
        let pubkey_line = key.public_key().to_openssh().expect("encode pubkey");
        std::fs::write(&path, format!("{pubkey_line}\n")).unwrap();
        let mut cache = AuthorizedKeysCache::new(path.clone());
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Listed
        );

        // The key leaves the file while this process cannot read it (handle
        // opened first; the mtime is put back afterwards). The new length
        // makes the cache reload — and the reload fails.
        let keep_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_permissions(std::fs::Permissions::from_mode(0o000))
            .unwrap();
        file.write_all(b"# revoked by the owner\n").unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(keep_mtime))
            .unwrap();
        drop(file);
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Unverifiable,
            "an unreadable file is not evidence of a revocation"
        );
        assert!(!cache.loaded, "the failed reload must be on record");

        // Read access comes back — with mtime and length exactly as the
        // failed reload recorded them.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), keep_mtime);
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Revoked,
            "a file that is readable again must be re-read"
        );
        assert!(cache.loaded);

        // A MISSING file still reads as unverifiable (not revoked), and is
        // picked up again once it is back.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Unverifiable
        );
        std::fs::write(&path, format!("{pubkey_line}\n")).unwrap();
        assert_eq!(
            cache.authorization_of_ed25519(&raw),
            KeyAuthorization::Listed
        );
    }

    #[test]
    fn append_authorized_key_adds_missing_key_and_reports_fingerprint() {
        let tmp = TempDir::new().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        let ak = ssh_dir.join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();

        let outcome = append_authorized_ed25519_key(&ak, &pubkey).unwrap();

        assert!(!outcome.already_present);
        assert!(outcome.warning.is_none());
        assert!(outcome.fingerprint.starts_with("SHA256:"));
        let content = std::fs::read_to_string(&ak).unwrap();
        assert!(content.contains("ssh-ed25519 "));
        // The pasted key's comment ("test") is preserved verbatim instead of a synthesized tag.
        assert!(content.contains(" test"));
        assert!(!content.contains("omt-authorized"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&ssh_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&ak).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn append_authorized_key_uses_private_unix_creation_modes() {
        let source = include_str!("ssh_keys.rs");
        let dir_builder_ext = ["DirBuilder", "Ext"].concat();
        let open_options_ext = ["OpenOptions", "Ext"].concat();
        let private_dir_mode = [".mode(0o", "700)"].concat();
        let private_file_mode = [".mode(0o", "600)"].concat();

        assert!(source.contains(&dir_builder_ext));
        assert!(source.contains(&open_options_ext));
        assert!(source.contains(&private_dir_mode));
        assert!(source.contains(&private_file_mode));
    }

    #[cfg(unix)]
    #[test]
    fn append_authorized_key_warns_for_loose_existing_ssh_dir_when_file_is_new() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::set_permissions(&ssh_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ak = ssh_dir.join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();

        let outcome = append_authorized_ed25519_key(&ak, &pubkey).unwrap();

        let warning = outcome.warning.expect("loose .ssh dir should warn");
        assert!(warning.contains(".ssh mode is 755"));
        assert_eq!(
            std::fs::metadata(&ssh_dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::metadata(&ak).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn append_authorized_key_dedupes_by_body_ignoring_comment() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();
        let body = pubkey.split_whitespace().nth(1).unwrap();
        std::fs::write(&ak, format!("ssh-ed25519 {body} existing-comment\n")).unwrap();

        let outcome = append_authorized_ed25519_key(&ak, &format!("{pubkey} new-comment")).unwrap();

        assert!(outcome.already_present);
        let lines: Vec<_> = std::fs::read_to_string(&ak)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn append_authorized_key_dedupes_option_prefixed_existing_key() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();
        let body = pubkey.split_whitespace().nth(1).unwrap();
        std::fs::write(
            &ak,
            format!("from=\"127.0.0.1\" ssh-ed25519 {body} constrained-comment\n"),
        )
        .unwrap();

        let outcome = append_authorized_ed25519_key(&ak, &format!("{pubkey} new-comment")).unwrap();

        assert!(outcome.already_present);
        let content = std::fs::read_to_string(&ak).unwrap();
        assert_eq!(content.matches("ssh-ed25519").count(), 1);
        assert_eq!(content.lines().count(), 1);
        assert!(!content.contains("omt-authorized"));
    }

    #[test]
    fn append_authorized_key_skips_mixed_existing_lines() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();
        let original_mixed_content =
            "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCbad legacy\nnot-a-key\n# comment\n\n";
        std::fs::write(&ak, original_mixed_content).unwrap();

        let outcome = append_authorized_ed25519_key(&ak, &pubkey).unwrap();

        assert!(!outcome.already_present);
        let content = std::fs::read_to_string(&ak).unwrap();
        assert!(content.starts_with(original_mixed_content));
        assert!(content.contains("ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCbad legacy"));
        assert!(content.contains("not-a-key"));
        assert!(content.contains("# comment\n\n"));
        assert!(content.contains("ssh-ed25519 "));
    }

    #[test]
    fn append_authorized_key_rejects_options_on_input() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();
        let err = append_authorized_ed25519_key(&ak, &format!("from=\"127.0.0.1\" {pubkey}"))
            .unwrap_err();
        assert!(format!("{err}").contains("options"));
    }

    #[test]
    fn append_authorized_key_concurrent_calls_leave_one_line() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();

        std::thread::scope(|scope| {
            for _ in 0..2 {
                let ak = ak.clone();
                let pubkey = pubkey.clone();
                scope.spawn(move || {
                    append_authorized_ed25519_key(&ak, &pubkey).unwrap();
                });
            }
        });

        let content = std::fs::read_to_string(&ak).unwrap();
        assert_eq!(
            content
                .lines()
                .filter(|l| l.starts_with("ssh-ed25519 "))
                .count(),
            1
        );
    }

    #[test]
    fn append_authorized_key_synthesizes_tag_when_no_comment() {
        let tmp = TempDir::new().unwrap();
        let ak = tmp.path().join("authorized_keys");
        let key = make_ed25519_key();
        let pubkey = key.public_key().to_openssh().unwrap();
        // Strip the comment to simulate a bare canonical key line.
        let body = pubkey.split_whitespace().nth(1).unwrap();
        let bare = format!("ssh-ed25519 {body}");

        let outcome = append_authorized_ed25519_key(&ak, &bare).unwrap();

        assert!(!outcome.already_present);
        let content = std::fs::read_to_string(&ak).unwrap();
        assert!(content.contains("ssh-ed25519 "));
        // No user comment → a synthesized origin tag is appended.
        assert!(content.contains("omt-authorized"));
    }
}
