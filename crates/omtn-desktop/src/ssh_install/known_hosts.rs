//! Known-host pins for the SSH install channel (gitea oh-my-term#5).
//!
//! Same discipline as omt's device TOFU: a host key is pinned only after the
//! user saw the full fingerprint on a native surface, and a later mismatch is
//! a hard stop — never a silent re-accept. The store is a 0600 sibling JSON of
//! desktop.json (agent-secrets.json precedent); it never holds credentials,
//! only {host, port, fingerprint, key type, pin time} rows.
//!
//! Pure std/serde — no tauri — so the engine tests drive it directly against
//! a temp dir.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// base64 (standard, no padding concerns — SHA-256 digests encode cleanly)
/// of the server public key bytes, exactly what we show the user.
pub const FP_V1: &str = "v1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnownHost {
    pub host: String,
    pub port: u16,
    /// SHA-256 of the server public key, base64-encoded (OpenSSH
    /// `SHA256:...` spelling without the prefix).
    pub fingerprint_b64: String,
    /// ssh key type as reported by the server (ssh-ed25519, rsa-sha2-256…).
    pub key_type: String,
    /// Scheme tag so a future fingerprint change can migrate old rows
    /// instead of reading them as mismatches.
    pub scheme: String,
    pub pinned_at_unix: u64,
    /// Last username for this host — convenience only, never a credential.
    pub username_hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyVerdict {
    /// No pin yet — first contact, the caller must run the TOFU flow.
    Unpinned,
    /// Pin matches.
    Trusted,
    /// A pin exists and does NOT match — hard stop. The only way forward is
    /// an explicit remove of the pinned row via a native confirmation.
    Mismatch,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    hosts: BTreeMap<String, KnownHost>,
}

impl StoreFile {
    fn key(host: &str, port: u16) -> String {
        format!("{host}:{port}")
    }
}

/// A known-hosts store backed by one JSON file. Load/save are explicit so
/// callers can batch; the desktop wrapper holds a lock across them.
#[derive(Debug)]
pub struct KnownHostsStore {
    path: PathBuf,
    file: StoreFile,
}

impl KnownHostsStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = if path.exists() {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            if raw.trim().is_empty() {
                StoreFile::default()
            } else {
                serde_json::from_str(&raw)
                    .map_err(|e| format!("corrupt known-hosts file {}: {e}", path.display()))?
            }
        } else {
            StoreFile::default()
        };
        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    pub fn check(&self, host: &str, port: u16, fingerprint_b64: &str) -> HostKeyVerdict {
        match self.file.hosts.get(&StoreFile::key(host, port)) {
            None => HostKeyVerdict::Unpinned,
            Some(pinned) if pinned.fingerprint_b64 == fingerprint_b64 => HostKeyVerdict::Trusted,
            Some(_) => HostKeyVerdict::Mismatch,
        }
    }

    /// The full pinned row (for authorization-context display).
    pub fn check_full(&self, host: &str, port: u16) -> Option<KnownHost> {
        self.file.hosts.get(&StoreFile::key(host, port)).cloned()
    }

    /// Record a pin after an explicit user TOFU approval. Replacing an
    /// existing row is refused here — a mismatch must go through
    /// [`KnownHostsStore::remove`] first (which itself sits behind a native
    /// confirmation in the command layer).
    pub fn pin(&mut self, entry: KnownHost) -> Result<(), String> {
        let key = StoreFile::key(&entry.host, entry.port);
        if let Some(existing) = self.file.hosts.get(&key) {
            if existing.fingerprint_b64 != entry.fingerprint_b64 {
                return Err(format!(
                    "host {}:{} is pinned to a different key — refusing to overwrite \
                     (remove the pin explicitly first)",
                    entry.host, entry.port
                ));
            }
        }
        self.file.hosts.insert(key, entry);
        self.save()
    }

    pub fn remove(&mut self, host: &str, port: u16) -> Result<bool, String> {
        let removed = self
            .file
            .hosts
            .remove(&StoreFile::key(host, port))
            .is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn list(&self) -> Vec<KnownHost> {
        self.file.hosts.values().cloned().collect()
    }

    /// Persist atomically (tmp + rename, 0600 — the file is trust state, not
    /// a secret, but tightening costs nothing).
    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let raw = serde_json::to_string_pretty(&self.file)
            .map_err(|e| format!("cannot serialize known hosts: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, raw.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("cannot replace {}: {e}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(host: &str, fp: &str) -> KnownHost {
        KnownHost {
            host: host.to_string(),
            port: 22,
            fingerprint_b64: fp.to_string(),
            key_type: "ssh-ed25519".to_string(),
            scheme: FP_V1.to_string(),
            pinned_at_unix: 1_700_000_000,
            username_hint: Some("root".to_string()),
        }
    }

    fn store_in(dir: &Path) -> KnownHostsStore {
        KnownHostsStore::load(&dir.join("ssh-known-hosts.json")).unwrap()
    }

    #[test]
    fn unpinned_then_trusted_then_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store_in(tmp.path());
        assert_eq!(s.check("h", 22, "AAA"), HostKeyVerdict::Unpinned);
        s.pin(entry("h", "AAA")).unwrap();
        assert_eq!(s.check("h", 22, "AAA"), HostKeyVerdict::Trusted);
        assert_eq!(s.check("h", 22, "BBB"), HostKeyVerdict::Mismatch);
        // A different port is a different row.
        assert_eq!(s.check("h", 2222, "AAA"), HostKeyVerdict::Unpinned);
    }

    #[test]
    fn pin_refuses_to_overwrite_a_different_key() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store_in(tmp.path());
        s.pin(entry("h", "AAA")).unwrap();
        let err = s.pin(entry("h", "BBB")).unwrap_err();
        assert!(err.contains("different key"), "unexpected: {err}");
        // Same fingerprint re-pin is idempotent.
        s.pin(entry("h", "AAA")).unwrap();
        assert_eq!(s.check("h", 22, "AAA"), HostKeyVerdict::Trusted);
    }

    #[test]
    fn remove_requires_explicit_call_and_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-known-hosts.json");
        {
            let mut s = KnownHostsStore::load(&path).unwrap();
            s.pin(entry("h", "AAA")).unwrap();
            assert!(s.remove("h", 22).unwrap());
            assert!(!s.remove("h", 22).unwrap());
        }
        // Round-trip: after remove nothing is pinned anymore.
        let s = KnownHostsStore::load(&path).unwrap();
        assert_eq!(s.check("h", 22, "AAA"), HostKeyVerdict::Unpinned);
        assert_eq!(s.list().len(), 0);
    }

    #[test]
    fn persists_and_reloads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-known-hosts.json");
        {
            let mut s = KnownHostsStore::load(&path).unwrap();
            s.pin(entry("alpha", "AA")).unwrap();
            s.pin(KnownHost {
                host: "beta".into(),
                port: 2222,
                ..entry("x", "BB")
            })
            .unwrap();
        }
        let s = KnownHostsStore::load(&path).unwrap();
        assert_eq!(s.check("alpha", 22, "AA"), HostKeyVerdict::Trusted);
        assert_eq!(s.check("beta", 2222, "BB"), HostKeyVerdict::Trusted);
        assert_eq!(s.list().len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "known-hosts file must be 0600");
        }
    }

    #[test]
    fn corrupt_file_is_a_hard_error_not_a_silent_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-known-hosts.json");
        std::fs::write(&path, b"{not json").unwrap();
        let err = KnownHostsStore::load(&path).unwrap_err();
        assert!(err.contains("corrupt"), "unexpected: {err}");
        // A silently-reset store would flip every pinned host back to
        // Unpinned — i.e. TOFU would happily re-pin an attacker's key.
    }

    #[test]
    fn empty_file_is_an_empty_store() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-known-hosts.json");
        std::fs::write(&path, b"").unwrap();
        let s = KnownHostsStore::load(&path).unwrap();
        assert_eq!(s.list().len(), 0);
    }
}
