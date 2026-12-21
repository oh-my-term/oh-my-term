//! Local pairing records (design §3.3, §4.2.4).
//!
//! A pairing is scoped by `(profile_id, server_id, user_id, peer_pubkey)`, so
//! switching accounts or servers can never resurrect trust granted under a
//! different identity. The file is JSON with an explicit schema version,
//! written atomically (same-directory temp file + rename) and readable only by
//! the current user. A corrupt file is reported, never replaced with an empty
//! store: losing pairings silently would also lose the key pins they carry.

use crate::domains::hex_encode;
use crate::{PeerError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub const STORE_SCHEMA: u32 = 1;
pub const MAX_REMEMBERED_ADDRS: usize = 4;

/// Scoping key of a pairing. Byte fields are stored as lowercase hex so the
/// JSON stays stable across architectures.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PairKey {
    pub profile_id: String,
    pub server_id: String,
    pub user_id: String,
    pub peer_pubkey: String,
}

impl PairKey {
    pub fn new(profile_id: &str, server_id: &[u8; 16], user_id: &str, peer_pubkey: &[u8; 32]) -> Self {
        Self {
            profile_id: profile_id.to_string(),
            server_id: hex_encode(server_id),
            user_id: user_id.to_string(),
            peer_pubkey: hex_encode(peer_pubkey),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRecord {
    pub key: PairKey,
    /// `peer_id` as displayed in the UI (base64url of the hashed pubkey).
    pub peer_id: String,
    pub name: String,
    pub os: String,
    pub paired_at_unix: i64,
    pub last_seen_unix: i64,
    /// Most recent working endpoints, newest first, at most
    /// [`MAX_REMEMBERED_ADDRS`].
    pub last_addrs: Vec<String>,
    #[serde(default)]
    pub auto_receive: bool,
}

impl PairingRecord {
    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.last_addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .collect()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    schema: u32,
    pairs: Vec<PairingRecord>,
}

pub struct PairingStore {
    path: PathBuf,
    records: BTreeMap<PairKey, PairingRecord>,
}

impl PairingStore {
    /// Load an existing file. A missing file yields an empty store; any other
    /// error (unreadable, malformed, wrong schema) is returned unchanged so
    /// the caller can surface it instead of silently dropping pairings.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    records: BTreeMap::new(),
                })
            }
            Err(e) => return Err(PeerError::Io(e)),
        };
        let file: StoreFile = serde_json::from_slice(&bytes)
            .map_err(|e| PeerError::Other(format!("pairing store is corrupt: {e}")))?;
        if file.schema != STORE_SCHEMA {
            return Err(PeerError::Other(format!(
                "unsupported pairing store schema {}",
                file.schema
            )));
        }
        let mut records = BTreeMap::new();
        for record in file.pairs {
            records.insert(record.key.clone(), record);
        }
        Ok(Self { path, records })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, key: &PairKey) -> Option<&PairingRecord> {
        self.records.get(key)
    }

    pub fn set_auto_receive(&mut self, key: &PairKey, enabled: bool) -> Result<()> {
        let record = self.records.get_mut(key).ok_or(PeerError::PairRejected)?;
        let previous = std::mem::replace(&mut record.auto_receive, enabled);
        if previous == enabled {
            return Ok(());
        }
        if let Err(error) = self.save() {
            if let Some(record) = self.records.get_mut(key) {
                record.auto_receive = previous;
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn contains(&self, key: &PairKey) -> bool {
        self.records.contains_key(key)
    }

    pub fn records(&self) -> impl Iterator<Item = &PairingRecord> {
        self.records.values()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Insert or replace a record (re-pairing refreshes display name/OS).
    pub fn upsert(&mut self, record: PairingRecord) {
        self.records.insert(record.key.clone(), record);
    }

    /// Remove one pairing. Returns the record so the caller can show the
    /// device that was forgotten.
    pub fn remove(&mut self, key: &PairKey) -> Option<PairingRecord> {
        self.records.remove(key)
    }

    /// All records tied to a peer key, regardless of profile/server/user.
    /// Used by the UI when the same device is paired under several profiles.
    pub fn find_by_peer(&self, peer_pubkey: &[u8; 32]) -> Vec<&PairingRecord> {
        let wanted = hex_encode(peer_pubkey);
        self.records
            .values()
            .filter(|record| record.key.peer_pubkey == wanted)
            .collect()
    }

    /// Move an address to the front of `last_addrs`, keeping the list bounded
    /// and duplicate-free.
    pub fn remember_addr(&mut self, key: &PairKey, addr: SocketAddr) -> bool {
        let Some(record) = self.records.get_mut(key) else {
            return false;
        };
        let value = addr.to_string();
        record.last_addrs.retain(|existing| existing != &value);
        record.last_addrs.insert(0, value);
        record.last_addrs.truncate(MAX_REMEMBERED_ADDRS);
        true
    }

    /// Forget every remembered address (e.g. after `key_mismatch` at all of
    /// them).
    pub fn clear_addrs(&mut self, key: &PairKey) -> bool {
        let Some(record) = self.records.get_mut(key) else {
            return false;
        };
        record.last_addrs.clear();
        true
    }

    /// Atomic save: write a temp file in the same directory, fsync it, then
    /// rename over the target.
    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
            restrict_dir(dir)?;
        }
        let file = StoreFile {
            schema: STORE_SCHEMA,
            pairs: self.records.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|e| PeerError::Other(format!("pairing store encode failed: {e}")))?;
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            use std::io::Write;
            let mut handle = options.open(&tmp)?;
            handle.write_all(&bytes)?;
            handle.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(unix)]
fn restrict_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(dir)?.permissions();
    if perms.mode() & 0o077 != 0 {
        perms.set_mode(0o700);
        std::fs::set_permissions(dir, perms)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("omt-peer-store-{tag}-{nanos}")).join("pairs.json")
    }

    fn record(key: &PairKey, name: &str) -> PairingRecord {
        PairingRecord {
            key: key.clone(),
            peer_id: "peer-id".into(),
            name: name.into(),
            os: "linux".into(),
            paired_at_unix: 100,
            last_seen_unix: 200,
            last_addrs: Vec::new(),
            auto_receive: false,
        }
    }

    #[test]
    fn pairings_roundtrip_and_are_scoped_by_account() {
        let path = temp_path("roundtrip");
        let key_a = PairKey::new("default", &[1u8; 16], "user-1", &[2u8; 32]);
        let key_b = PairKey::new("default", &[1u8; 16], "user-2", &[2u8; 32]);
        let mut store = PairingStore::load(&path).unwrap();
        store.upsert(record(&key_a, "laptop"));
        store.upsert(record(&key_b, "other-account"));
        store.set_auto_receive(&key_a, true).unwrap();

        let reloaded = PairingStore::load(&path).unwrap();
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded.get(&key_a).unwrap().name, "laptop");
        assert!(reloaded.get(&key_a).unwrap().auto_receive);
        assert!(!reloaded.get(&key_b).unwrap().auto_receive);
        assert_eq!(reloaded.find_by_peer(&[2u8; 32]).len(), 2);

        let other_profile = PairKey::new("p_deadbeef", &[1u8; 16], "user-1", &[2u8; 32]);
        assert!(reloaded.get(&other_profile).is_none());

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn remembered_addresses_are_bounded_and_newest_first() {
        let path = temp_path("addrs");
        let key = PairKey::new("default", &[1u8; 16], "user-1", &[2u8; 32]);
        let mut store = PairingStore::load(&path).unwrap();
        store.upsert(record(&key, "laptop"));
        for port in 1..=6u16 {
            let addr: SocketAddr = format!("192.168.1.10:{port}").parse().unwrap();
            assert!(store.remember_addr(&key, addr));
        }
        let record = store.get(&key).unwrap();
        assert_eq!(record.last_addrs.len(), MAX_REMEMBERED_ADDRS);
        assert_eq!(record.last_addrs[0], "192.168.1.10:6");
        // Re-remembering an existing address moves it to the front without
        // duplicating.
        let again: SocketAddr = "192.168.1.10:3".parse().unwrap();
        store.remember_addr(&key, again);
        let record = store.get(&key).unwrap();
        assert_eq!(record.last_addrs[0], "192.168.1.10:3");
        assert_eq!(
            record.last_addrs.iter().filter(|a| *a == "192.168.1.10:3").count(),
            1
        );
        store.clear_addrs(&key);
        assert!(store.get(&key).unwrap().last_addrs.is_empty());
        let missing = PairKey::new("default", &[1u8; 16], "user-1", &[9u8; 32]);
        assert!(!store.remember_addr(&missing, again));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_store_is_reported_and_left_intact() {
        let path = temp_path("corrupt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        assert!(PairingStore::load(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn remove_unpairs_only_the_exact_scope() {
        let path = temp_path("remove");
        let key = PairKey::new("default", &[1u8; 16], "user-1", &[2u8; 32]);
        let other = PairKey::new("default", &[1u8; 16], "user-1", &[3u8; 32]);
        let mut store = PairingStore::load(&path).unwrap();
        store.upsert(record(&key, "a"));
        store.upsert(record(&other, "b"));
        assert!(store.remove(&key).is_some());
        assert!(store.get(&other).is_some());
        assert!(store.remove(&key).is_none());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
