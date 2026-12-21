//! Per-process registry of Ed25519 user pubkeys that omtc has accepted as
//! authorized intent signers, used by the issue-#66 rename-intent flow.
//!
//! Membership lifecycle (planned):
//!
//! - **Insert**: at `TypeAuth` handle time, after omtc has verified the
//!   browser's transport identity and authorized_keys membership. Rename
//!   requests also lazily insert `intent.user_pubkey` when that raw Ed25519
//!   key is already present in authorized_keys; this lets the Devices page
//!   rename before any terminal AUTH has warmed the registry.
//! - **Lookup**: in rename-intent verification — `verify_intent` recomputes
//!   the canonical bytes and `verify_strict`s the signature; this store
//!   then asserts that the embedded `intent.user_pubkey` is one omtc has
//!   actually been told to trust by the auth handshake. Without this gate,
//!   a compromised omts could craft an intent signed by an attacker-held
//!   keypair and embed the matching pubkey — the signature would verify
//!   in isolation, but the pubkey was never authorized.
//! - **Remove**: on transport disconnect / WS close the whole registry is
//!   cleared (issue #184 N4). omtc multiplexes every browser session over
//!   one /ws/client connection, so a disconnect ends ALL of them — keeping
//!   the pubkeys would grant rename-intent signing rights for the process
//!   lifetime to browsers that are long gone. Reconnected browsers re-AUTH
//!   and repopulate the registry.
//!
//! During the transition window, handlers can still fall back to legacy
//! unsigned rename when `enforce_rename_intent` is off. Once enforcement is
//! on, unsigned and unauthorized-pubkey intents are rejected.
//!
//! Concurrency model: `Arc<Mutex<HashSet<[u8; 32]>>>`. The set is small
//! (one entry per concurrently-connected browser, typically <10) so a
//! mutex is fine; no lock-free contention pressure expected.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// Length of an Ed25519 verifying key in bytes. Mirror
/// `omt_common::rename_intent::PUBKEY_LEN` to keep the type self-contained.
pub const PUBKEY_LEN: usize = 32;

/// Thread-safe set of authorized user pubkeys.
#[derive(Clone, Default)]
pub struct TrustedUserPubkeys {
    inner: Arc<Mutex<HashSet<Vec<u8>>>>,
    /// The subset whose authority is a password login rather than a line in
    /// `authorized_keys` (issue #16 W6-03). The re-check against
    /// `authorized_keys` must leave these alone: their key is legitimately
    /// not in the file.
    password_granted: Arc<Mutex<HashSet<Vec<u8>>>>,
}

impl TrustedUserPubkeys {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a pubkey to the trusted set. Idempotent — re-inserting the same
    /// pubkey is a no-op.
    pub fn insert(&self, pubkey: impl AsRef<[u8]>) {
        self.inner.lock().unwrap().insert(pubkey.as_ref().to_vec());
    }

    /// Add a pubkey vouched for by a password login (see
    /// [`Self::password_granted`]). Also counts as authorized.
    pub fn insert_password_granted(&self, pubkey: impl AsRef<[u8]>) {
        self.inner.lock().unwrap().insert(pubkey.as_ref().to_vec());
        self.password_granted
            .lock()
            .unwrap()
            .insert(pubkey.as_ref().to_vec());
    }

    /// True iff the pubkey was registered through a password login, so an
    /// `authorized_keys` that does not list it says nothing about it.
    pub fn is_password_granted(&self, pubkey: &[u8]) -> bool {
        self.password_granted.lock().unwrap().contains(pubkey)
    }

    /// Remove a pubkey. No-op if absent.
    pub fn remove(&self, pubkey: &[u8]) -> bool {
        self.password_granted.lock().unwrap().remove(pubkey);
        self.inner.lock().unwrap().remove(pubkey)
    }

    /// True iff the pubkey has been registered as authorized.
    pub fn is_authorized(&self, pubkey: &[u8]) -> bool {
        self.inner.lock().unwrap().contains(pubkey)
    }

    /// Number of currently-registered pubkeys. Intended for diagnostics
    /// and tests, not hot-path use.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().is_empty()
    }

    /// Drop every registered pubkey. Called when the omts transport
    /// connection goes down (issue #184 N4): omtc multiplexes every browser
    /// session over ONE /ws/client connection, so a disconnect ends all of
    /// them — the registry would otherwise keep granting rename-intent
    /// signing rights for the process lifetime to pubkeys whose browsers
    /// are long gone. Reconnected browsers re-run the AUTH handshake and
    /// repopulate the registry.
    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
        self.password_granted.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_unauthorized() {
        let store = TrustedUserPubkeys::new();
        let pk = [0u8; PUBKEY_LEN];
        assert!(!store.is_authorized(&pk));
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());
    }

    #[test]
    fn insert_then_authorized() {
        let store = TrustedUserPubkeys::new();
        let pk = [0xab; PUBKEY_LEN];
        store.insert(pk);
        assert!(store.is_authorized(&pk));
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn insert_is_idempotent() {
        let store = TrustedUserPubkeys::new();
        let pk = [0x01; PUBKEY_LEN];
        store.insert(pk);
        store.insert(pk);
        store.insert(pk);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn remove_present_returns_true() {
        let store = TrustedUserPubkeys::new();
        let pk = [0x02; PUBKEY_LEN];
        store.insert(pk);
        assert!(store.remove(&pk));
        assert!(!store.is_authorized(&pk));
    }

    #[test]
    fn remove_absent_returns_false() {
        let store = TrustedUserPubkeys::new();
        let pk = [0x03; PUBKEY_LEN];
        assert!(!store.remove(&pk));
    }

    #[test]
    fn distinct_pubkeys_are_independent() {
        let store = TrustedUserPubkeys::new();
        let a = [0x10; PUBKEY_LEN];
        let b = [0x20; PUBKEY_LEN];
        store.insert(a);
        assert!(store.is_authorized(&a));
        assert!(!store.is_authorized(&b));
    }

    #[test]
    fn clone_shares_state() {
        // Arc semantics: cloning the handle observes the same underlying set.
        let store = TrustedUserPubkeys::new();
        let view = store.clone();
        let pk = [0x99; PUBKEY_LEN];
        store.insert(pk);
        assert!(view.is_authorized(&pk));
        assert_eq!(view.len(), 1);
    }

    /// issue #16 W6-03: a password-granted pubkey is authorized and marked,
    /// so the authorized_keys re-check can tell it apart from a listed key.
    #[test]
    fn password_granted_pubkey_is_authorized_and_marked() {
        let store = TrustedUserPubkeys::new();
        let listed = [0x40; PUBKEY_LEN];
        let password = [0x50; PUBKEY_LEN];
        store.insert(listed);
        store.insert_password_granted(password);
        assert!(store.is_authorized(&password));
        assert!(store.is_password_granted(&password));
        assert!(!store.is_password_granted(&listed));
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn remove_and_clear_drop_the_password_grant_too() {
        let store = TrustedUserPubkeys::new();
        let a = [0x60; PUBKEY_LEN];
        let b = [0x70; PUBKEY_LEN];
        store.insert_password_granted(a);
        store.insert_password_granted(b);
        assert!(store.remove(&a));
        assert!(!store.is_password_granted(&a));
        store.clear();
        assert!(!store.is_password_granted(&b));
        assert!(!store.is_authorized(&b));
    }

    #[test]
    fn clear_drops_every_pubkey() {
        // Issue #184 N4: the transport-clears-on-disconnect contract. After
        // clear(), no previously-registered pubkey may keep signing rights.
        let store = TrustedUserPubkeys::new();
        for b in 0x40u8..0x50 {
            store.insert([b; PUBKEY_LEN]);
        }
        assert_eq!(store.len(), 16);
        store.clear();
        assert!(store.is_empty());
        for b in 0x40u8..0x50 {
            assert!(!store.is_authorized(&[b; PUBKEY_LEN]));
        }
    }
}
