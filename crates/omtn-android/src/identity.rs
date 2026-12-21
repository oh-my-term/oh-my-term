//! Per-device signing identity.
//!
//! Keys are stored in PKCS#8 PEM format (differs intentionally from the desktop
//! OpenSSH format — see spec §4.1).

use std::path::Path;

#[cfg(test)]
use ed25519_dalek::SigningKey;
use omt_common::identity_signature::IdentitySignatureAlgorithm;
#[cfg(test)]
use omt_common::identity_signature::IdentitySigningKey;
use sha2::{Digest, Sha256};

use crate::error::{MobileError, Result};
use crate::identity_registry::{self as registry, IdentityKeyEntry, RegistryStore};

#[path = "../../omtn_identity.rs"]
mod shared;
use shared::resolve_implicit_target;
pub use shared::{resolve_target_with, RegistryBindingView, RegistryKeyView, RegistryView};

pub use crate::identity_dialog::{
    key_generate_dialog_message, key_import_dialog_message, key_protection_off_dialog_message,
    key_remove_dialog_message, reset_dialog_message,
};

pub use crate::identity_key::Identity;
use crate::identity_registry::entry_pubkey_raw;

/// Load the identity from `path` if it exists; otherwise generate a new one,
/// write it atomically with 0600 permissions, and return it.
///
/// If the file exists but is malformed, returns `Err` — we never silently
/// overwrite an existing key file.
pub fn load_or_generate(identity_pem_path: &Path) -> Result<Identity> {
    if identity_pem_path.exists() {
        let pem = std::fs::read_to_string(identity_pem_path)?;
        return Identity::from_pkcs8_pem(&pem);
    }

    // Generate under the §2 store lock, RE-CHECKING existence first: the
    // pre-lock check races a concurrent first-generation (two callers both
    // see "no file"), and without the in-lock re-check the second caller
    // would overwrite the first caller's key with a different one — the
    // first caller's returned identity and the on-disk key would diverge
    // (codex 复审 P1). The re-check makes the second caller ADOPT the
    // first caller's key instead.
    let _guard = crate::identity_keystore::identity_store_write_lock();
    load_or_generate_locked(identity_pem_path)
}

/// Load or generate with the §2 identity store write lock already held.
fn load_or_generate_locked(identity_pem_path: &Path) -> Result<Identity> {
    if identity_pem_path.exists() {
        let pem = std::fs::read_to_string(identity_pem_path)?;
        return Identity::from_pkcs8_pem(&pem);
    }
    let identity = Identity::generate_for(IdentitySignatureAlgorithm::EcdsaP384Sha384);
    write_identity(identity_pem_path, &identity)?;
    Ok(identity)
}

/// Replace the stored identity atomically with a newly generated key
/// (FORCE semantics — the existing key is discarded). Takes the §2 store
/// lock: concurrent writers would otherwise each generate a DIFFERENT
/// identity and fight over the same `.identity.pem.tmp` (codex P2). The
/// non-destructive "ensure a key exists" entry is [`load_or_generate`],
/// whose in-lock re-check adopts an existing key instead of replacing it.
pub fn regenerate(identity_pem_path: &Path) -> Result<Identity> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let identity = Identity::generate_for(IdentitySignatureAlgorithm::EcdsaP384Sha384);
    write_identity(identity_pem_path, &identity)?;
    Ok(identity)
}

/// Atomically persist `identity` at `identity_pem_path` (tmp + rename, same
/// private-file handling as `regenerate`). Shared by regenerate and the
/// confirmed backup import. codex r3-m 顺手项: goes through the shared
/// `write_private_atomic` so the PEM gets the data fsync + directory sync
/// the key files already have (the old write_private_file did neither), and
/// a durability hiccup AFTER the rename is a logged warning, never a
/// reported failure — the new pem is in place either way.
pub fn write_identity(identity_pem_path: &Path, identity: &Identity) -> Result<()> {
    let pem = identity.to_pkcs8_pem()?;

    crate::identity_keystore::write_private_atomic(
        identity_pem_path,
        ".identity.pem.tmp",
        pem.as_bytes(),
    )
    .map_err(MobileError::Identity)?
    .into_plain("identity.pem")
    .map_err(MobileError::Identity)?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Registry-backed multi-key resolution (gitea#5 B2-b step 3)
//
// Semantics mirror the desktop `resolve_target_with` (contract b2a §1.2/§2
// applies to mobile verbatim, b2b §3): the registry lives in the keystore
// (`crate::identity_keystore`), keys in `identity_keys/<keyId>.key`; the
// mobile "pure auto" equivalent is the legacy `identity.pem` path, reached
// only when the registry is EMPTY (fresh install before the first key
// operation, or an explicitly version-pinned keyRef over an empty registry).
// ---------------------------------------------------------------------------

/// Bridge-result alias for the registry layer: errors are the stable String
/// codes omta classifies by prefix (see [`crate::error::identity_error`]) —
/// deliberately NOT the crate [`Result`], whose `MobileError` rendering
/// (`identity: …`) would break that classification.
pub type RegistryResult<T> = std::result::Result<T, String>;

/// Which key a command should operate on, supplied by (new) omta alongside
/// the payload. Old pages send nothing (`key_ref: None`) — that absence is
/// exactly what the compat guard detects (contract b2a §2: a legacy page
/// must not silently sign with the default key while device overrides
/// exist).
///
/// `global: true` is the explicit "I mean the default identity" marker used
/// by the flows the contract pins to the global identity (first device
/// pairing, settings pages, import verification). Only new pages know to
/// send it, so it cannot widen what a legacy page may do.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyRefParams {
    #[serde(default)]
    pub global: bool,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    /// Pinned by the page's operation snapshot; compared against the
    /// effective binding (`identity_binding_changed` on mismatch).
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default)]
    pub binding_version: Option<u64>,
}

/// The resolved target of an identity command.
#[derive(Debug, Clone)]
pub enum TargetKey {
    /// A registered keystore entry: `identity_keys/<keyId>.key`.
    Registered(IdentityKeyEntry),
    /// The legacy single-key path (`identity.pem`, generating on first use).
    LegacyPem,
}

const EMPTY_REGISTRY_TARGET: TargetKey = TargetKey::LegacyPem;

/// The keyId a target resolves to (empty string = the legacy pem path).
pub fn target_key_id(target: &TargetKey) -> String {
    match target {
        TargetKey::Registered(entry) => entry.key_id.clone(),
        TargetKey::LegacyPem => String::new(),
    }
}

/// The keystore registry snapshot for command entry points: strict read +
/// invariant validation (the desktop `store_snapshot_assuming_lock`
/// semantics — corruption surfaces as an error, never degrades to "no
/// identity" and a generated replacement).
pub fn registry_snapshot(root: &Path) -> RegistryResult<RegistryStore> {
    let store = crate::identity_keystore::read_store(root)?;
    registry::validate_invariants(&store)?;
    Ok(store)
}

/// Resolve WITHOUT loading any private key — for surfaces that only need to
/// NAME the target (the authorize confirm dialog names the target key's
/// fingerprint from the registry's public data).
pub fn resolve_target(root: &Path, key_ref: Option<&KeyRefParams>) -> RegistryResult<TargetKey> {
    let store = registry_snapshot(root)?;
    resolve_target_with(&store, key_ref)
}

/// Whether the key file at `path` is a protected container: the `OMTK`
/// magic head (contract b2b §1.1). Plaintext keys are PEM by content.
pub fn key_file_is_container(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0; crate::identity_container::MAGIC.len()];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok()
        && crate::identity_container::is_container(&head)
}

struct KeySlot {
    identity: Identity,
    last_used_at: std::time::Instant,
    last_user_unlock_at: std::time::Instant,
}

/// Only a successful interactive unlock can publish a verified identity.
/// Using it refreshes idle time without extending the confirmation window.
#[derive(Default)]
pub struct UnlockSlots {
    slots: std::sync::Mutex<std::collections::HashMap<String, KeySlot>>,
}

impl UnlockSlots {
    fn load(&self, key_id: &str) -> Option<Identity> {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        let slot = slots.get_mut(key_id)?;
        slot.last_used_at = std::time::Instant::now();
        Some(slot.identity.clone())
    }

    fn publish(&self, key_id: &str, identity: Identity) {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        let now = std::time::Instant::now();
        slots.insert(
            key_id.to_string(),
            KeySlot {
                identity,
                last_used_at: now,
                last_user_unlock_at: now,
            },
        );
    }

    pub fn is_unlocked(&self, key_id: &str) -> bool {
        let slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.contains_key(key_id)
    }

    pub fn evict(&self, key_id: &str) {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.remove(key_id);
    }

    pub fn last_user_unlock_at(&self, key_id: &str) -> Option<std::time::Instant> {
        let slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.get(key_id).map(|s| s.last_user_unlock_at)
    }
}

pub fn global_slots() -> &'static UnlockSlots {
    static SLOTS: std::sync::OnceLock<UnlockSlots> = std::sync::OnceLock::new();
    SLOTS.get_or_init(UnlockSlots::default)
}

/// Load the private key a resolved target names.
///
/// Registered entries read `identity_keys/<keyId>.key`:
/// - a missing file is corruption (`key_file_unavailable`), never a rebuild
///   or a fallback (contract b2b §4.4);
/// - the registry's `protected` marker must agree with the file's form
///   (`OMTK` container vs plaintext PEM) — a mismatch is drift/tampering,
///   `key_file_invalid` (contract b2b §1.1);
/// - a container needs a prior unlock: an in-process slot serves the cached
///   key (no passphrase), otherwise the stable code `passphrase_required`
///   tells omta to prompt (contract b2b §1.3 third row);
/// - the loaded plaintext key must still hash to the entry's keyId
///   (`identity_key_changed`), so a swapped file never signs silently.
///
/// The legacy pem target keeps the historical `load_or_generate` behavior.
pub fn load_target(
    root: &Path,
    pem_path: &Path,
    target: &TargetKey,
    slots: &UnlockSlots,
) -> RegistryResult<Identity> {
    load_target_inner(root, pem_path, target, slots, false)
}

/// Same load, but the caller ALREADY holds the §2 store lock (the guarded
/// sign/unlock entries) — the marker reconcile uses the locked core instead
/// of re-acquiring.
fn load_target_locked(
    root: &Path,
    pem_path: &Path,
    target: &TargetKey,
    slots: &UnlockSlots,
) -> RegistryResult<Identity> {
    load_target_inner(root, pem_path, target, slots, true)
}

fn load_target_inner(
    root: &Path,
    pem_path: &Path,
    target: &TargetKey,
    slots: &UnlockSlots,
    locked: bool,
) -> RegistryResult<Identity> {
    match target {
        TargetKey::LegacyPem => {
            if locked {
                load_or_generate_locked(pem_path).map_err(|e| e.to_string())
            } else {
                load_or_generate(pem_path).map_err(|e| e.to_string())
            }
        }
        TargetKey::Registered(entry) => {
            let path = crate::identity_keystore::key_file_path(root, &entry.key_id);
            let bytes = std::fs::read(&path).map_err(|e| {
                format!("key_file_unavailable: failed to read the registered key file: {e}")
            })?;
            if locked {
                reconcile_protected_marker_locked(root, entry)?;
            } else {
                reconcile_protected_marker(root, entry)?;
            }
            if crate::identity_container::is_container(&bytes) {
                // codex P2: structural validation BEFORE the first prompt —
                // a bad version/kdf_id/param window must surface as the
                // non-retryable key_file_invalid now, not after the user
                // typed a passphrase into a container that can never open.
                crate::identity_container::validate_structure(&bytes).map_err(|e| e.to_string())?;
                // Verified-at-publish cache hit, else the unlock prompt.
                return match slots.load(&entry.key_id) {
                    Some(identity) => Ok(identity),
                    None => Err(crate::error::PASSPHRASE_REQUIRED.to_string()),
                };
            }
            let identity = identity_from_pem_bytes(&bytes)?;
            let live_id = crate::identity_keystore::key_id_of(&identity);
            if live_id != entry.key_id {
                return Err(crate::error::identity_error(
                    crate::error::IDENTITY_KEY_CHANGED,
                    &format!(
                        "the registered key file no longer matches its keyId (expected {}, found {live_id}) — re-register it",
                        entry.key_id
                    ),
                ));
            }
            Ok(identity)
        }
    }
}

/// Parse the plaintext PEM branch of a registered key file.
fn identity_from_pem_bytes(bytes: &[u8]) -> RegistryResult<Identity> {
    let pem = std::str::from_utf8(bytes)
        .map_err(|e| format!("key_file_invalid: registered key file is not PEM text: {e}"))?;
    Identity::from_pkcs8_pem(pem).map_err(|e| format!("key_file_invalid: {e}"))
}

/// Contract b2b §1.1 (勘误 C): the key FILE's form is authoritative and the
/// registry's protected marker is bookkeeping that self-heals under the §2
/// write lock. set_protection is a two-rename transaction (key file first,
/// marker second); a process death between the renames leaves the material
/// and the user's passphrase intact with a stale marker — a hard
/// `key_file_invalid` there would brick a key no command can re-open
/// (import refuses the same keyId, remove/reset only destroy). Heal
/// direction is file → marker ONLY: the key file is 0600 app-private and
/// writable solely through native commands under this same lock, and the
/// swapped-file boundary remains the loaded-key-must-hash-to-entry-keyId
/// guard (`identity_key_changed`), never the marker.
///
/// Caller must NOT already hold the write lock.
fn reconcile_protected_marker(root: &Path, entry: &IdentityKeyEntry) -> RegistryResult<()> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    reconcile_protected_marker_locked(root, entry)
}

/// Lock-held core: re-read file + markers + store INSIDE the lock (§2
/// re-read-validate-apply) and converge the marker to the file's form.
/// Every failure path leaves the stored state untouched — retryable.
fn reconcile_protected_marker_locked(root: &Path, entry: &IdentityKeyEntry) -> RegistryResult<()> {
    let bytes = std::fs::read(crate::identity_keystore::key_file_path(root, &entry.key_id))
        .map_err(|e| {
            format!("key_file_unavailable: failed to read the registered key file: {e}")
        })?;
    let mut markers = crate::identity_keystore::read_protected_markers(root)?;
    let file_is_container = crate::identity_container::is_container(&bytes);
    if markers.get(&entry.key_id).copied().unwrap_or(false) == file_is_container {
        return Ok(());
    }
    // The entry may have vanished while we raced to the lock — healing a
    // marker for a key the registry no longer lists writes bookkeeping for
    // nothing. Skip; the caller's own snapshot checks decide what a removed
    // entry means.
    let store = registry_snapshot(root)?;
    if !store.keys.iter().any(|k| k.key_id == entry.key_id) {
        return Ok(());
    }
    if file_is_container {
        markers.insert(entry.key_id.clone(), true);
    } else {
        markers.remove(&entry.key_id);
    }
    crate::identity_keystore::write_store_with_markers(root, &store, &markers)
        .map(|outcome| {
            if let crate::identity_keystore::AtomicWriteOutcome::RenamedDurabilityUnconfirmed(
                reason,
            ) = outcome
            {
                tracing::warn!(
                    "protected markers: in place but directory sync unconfirmed ({reason})"
                );
            }
        })
        .map_err(|e| format!("protected marker reconcile failed (retryable): {e}"))
}

/// Unlock a passphrase-protected key into its slot (the `unlock_identity`
/// core, contract b2b §3). Returns the key's SSH public-key line.
///
/// Containers: decrypt (structure errors `key_file_invalid` — not
/// retryable; tag failures `passphrase_invalid` — retryable), verify the
/// decrypted key IS the registered key, publish the slot (interactive
/// stamps refresh here and only here). Plaintext keys unlock idempotently
/// (the file loads without a passphrase — success, no slot needed). The
/// legacy pem target keeps its historical behavior.
pub fn unlock_target(
    root: &Path,
    pem_path: &Path,
    target: &TargetKey,
    passphrase: &str,
    slots: &UnlockSlots,
) -> RegistryResult<String> {
    unlock_target_inner(root, pem_path, target, passphrase, slots, false)
}

fn unlock_target_locked(
    root: &Path,
    pem_path: &Path,
    target: &TargetKey,
    passphrase: &str,
    slots: &UnlockSlots,
) -> RegistryResult<String> {
    unlock_target_inner(root, pem_path, target, passphrase, slots, true)
}

fn unlock_target_inner(
    root: &Path,
    pem_path: &Path,
    target: &TargetKey,
    passphrase: &str,
    slots: &UnlockSlots,
    locked: bool,
) -> RegistryResult<String> {
    match target {
        TargetKey::LegacyPem => {
            let identity = if locked {
                load_or_generate_locked(pem_path).map_err(|e| e.to_string())?
            } else {
                load_or_generate(pem_path).map_err(|e| e.to_string())?
            };
            Ok(crate::identity_keystore::pubkey_ssh_line(&identity))
        }
        TargetKey::Registered(entry) => {
            let path = crate::identity_keystore::key_file_path(root, &entry.key_id);
            let bytes = std::fs::read(&path).map_err(|e| {
                format!("key_file_unavailable: failed to read the registered key file: {e}")
            })?;
            if locked {
                reconcile_protected_marker_locked(root, entry)?;
            } else {
                reconcile_protected_marker(root, entry)?;
            }
            if !crate::identity_container::is_container(&bytes) {
                // Plaintext: idempotent success (verified through the same
                // load path the sign commands use).
                let identity = identity_from_pem_bytes(&bytes)?;
                let live_id = crate::identity_keystore::key_id_of(&identity);
                if live_id != entry.key_id {
                    return Err(crate::error::identity_error(
                        crate::error::IDENTITY_KEY_CHANGED,
                        &format!(
                            "the registered key file no longer matches its keyId (expected {}, found {live_id}) — re-register it",
                            entry.key_id
                        ),
                    ));
                }
                return Ok(crate::identity_keystore::pubkey_ssh_line(&identity));
            }
            let identity = decrypt_registered_identity(entry, &bytes, passphrase)?;
            slots.publish(&entry.key_id, identity);
            Ok(entry.pubkey_ssh.clone())
        }
    }
}

/// One-shot resolve + load for the pubkey/sign commands.
pub fn resolve_and_load(
    root: &Path,
    pem_path: &Path,
    key_ref: Option<&KeyRefParams>,
    slots: &UnlockSlots,
) -> RegistryResult<(TargetKey, Identity)> {
    let store = registry_snapshot(root)?;
    let target = resolve_target_with(&store, key_ref)?;
    let identity = load_target(root, pem_path, &target, slots)?;
    Ok((target, identity))
}

/// A resolved+loaded identity WITH the §2 store lock still held (drops when
/// this struct drops). The guarded entries exist so snapshot validation,
/// key load and the USE of the key (signature / slot publish) are one
/// atomic step against registry mutations — closing the validate→sign gap
/// a concurrent binding/default change could otherwise slip into
/// (b2a §1.2 sign-time snapshot check; codex P1-1).
pub struct GuardedIdentity {
    pub target: TargetKey,
    pub identity: Identity,
    _guard: std::sync::MutexGuard<'static, ()>,
}

pub fn resolve_and_load_guarded(
    root: &Path,
    pem_path: &Path,
    key_ref: Option<&KeyRefParams>,
    slots: &UnlockSlots,
) -> RegistryResult<GuardedIdentity> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let store = registry_snapshot(root)?;
    let target = resolve_target_with(&store, key_ref)?;
    let identity = load_target_locked(root, pem_path, &target, slots)?;
    Ok(GuardedIdentity {
        target,
        identity,
        _guard,
    })
}

/// The unlock command core under one guard: resolve (snapshot validation)
/// → decrypt → slot publish, with no binding mutation window in between
/// (codex P1-1 second arm).
pub fn unlock_target_guarded(
    root: &Path,
    pem_path: &Path,
    key_ref: Option<&KeyRefParams>,
    passphrase: &str,
    slots: &UnlockSlots,
) -> RegistryResult<String> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let store = registry_snapshot(root)?;
    let target = resolve_target_with(&store, key_ref)?;
    unlock_target_locked(root, pem_path, &target, passphrase, slots)
}

/// The SSH fingerprint ("SHA256:…") of a registry entry's public key —
/// names a key in the authorize confirm dialog without touching the
/// private key file.
pub fn entry_fingerprint(entry: &IdentityKeyEntry) -> RegistryResult<String> {
    let pubkey = ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh)
        .map_err(|e| format!("key_file_invalid: registered public key unparsable: {e}"))?;
    Ok(pubkey.fingerprint(ssh_key::HashAlg::Sha256).to_string())
}

// ---------------------------------------------------------------------------
// Key info (gitea#5 B2-b step 5, contract b2b §3)
// ---------------------------------------------------------------------------

/// Best-effort context about a key, for the unlock prompt (the mobile
/// `get_identity_key_info`; omta's `_unlockIdentityInteractive` calls it and
/// degrades to a bare prompt on older omtn). Read-only by contract: never
/// prompts, never signs, succeeds while the key is locked — describing the
/// locked key is the point.
///
/// `path` carries the registry COMMENT as the display name (contract b2b §2
/// 裁决③: mobile has no path concept, `identity_keys[].path` is always
/// null); the field name stays for omta shape compatibility.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityKeyInfo {
    /// Display name (the registry comment; `"identity.pem"` for the legacy
    /// single-key target).
    pub path: String,
    /// SSH fingerprint ("SHA256:…") — names the key in the prompt copy.
    pub fingerprint: String,
    /// The key file is a passphrase container (the file's actual form —
    /// descriptive only; marker consistency is enforced at load/unlock).
    pub encrypted: bool,
    /// A signing key for this keyId is cached in native memory.
    pub unlocked: bool,
}

/// The `get_identity_key_info` core. A keyRef resolves through the full
/// snapshot validation; NO keyRef deliberately bypasses the context guard
/// (desktop parity: the prompt must be able to NAME the key even while a
/// per-device binding exists — the guarded operation is the unlock).
pub fn get_identity_key_info(
    root: &Path,
    pem_path: &Path,
    key_ref: Option<&KeyRefParams>,
    slots: &UnlockSlots,
) -> RegistryResult<IdentityKeyInfo> {
    let target = match key_ref {
        Some(kr) => resolve_target(root, Some(kr))?,
        None => resolve_implicit_target(&registry_snapshot(root)?)?,
    };
    match target {
        TargetKey::LegacyPem => {
            // Detect only, never generate (desktop codex round-10 finding 3:
            // a descriptive query must not materialize a key).
            let pem = std::fs::read_to_string(pem_path).map_err(|e| {
                format!("key_file_unavailable: no legacy identity key to describe: {e}")
            })?;
            let identity =
                Identity::from_pkcs8_pem(&pem).map_err(|e| format!("key_file_invalid: {e}"))?;
            Ok(IdentityKeyInfo {
                path: "identity.pem".to_string(),
                fingerprint: identity.ssh_fingerprint(),
                encrypted: false, // the pem form is never a container
                unlocked: false,  // plaintext loads without a passphrase
            })
        }
        TargetKey::Registered(entry) => Ok(IdentityKeyInfo {
            path: entry.comment.clone(),
            fingerprint: entry_fingerprint(&entry)?,
            encrypted: key_file_is_container(&crate::identity_keystore::key_file_path(
                root,
                &entry.key_id,
            )),
            unlocked: slots.is_unlocked(&entry.key_id),
        }),
    }
}

// ---------------------------------------------------------------------------
// Binding mutations (gitea#5 B2-b step 4, contract b2b §2/§3)
//
// Command flow = plan → system-dialog confirm → apply. The PLAN half reads a
// snapshot and freezes everything the user will approve (the complete
// old→new transition — the desktop `binding_change_fields` info set). The
// APPLY half re-reads the registry UNDER THE STORE WRITE LOCK and
// re-validates BOTH the explicit binding state AND the effective identity
// the approval showed: between the read and the approval the registry may
// have moved (a concurrent invoke, a second surface, a background
// migration), and an approval must never act on a world it did not
// describe (P1-1: apply 锁内重读校验旧状态，不匹配即拒).
// ---------------------------------------------------------------------------

/// The explicit binding an approval saw (`None` = unbound).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldBinding {
    pub key_id: String,
    pub version: u64,
}

/// The effective identity an approval showed — follower state included, so
/// a default switch that happened while the dialog was open also refuses
/// the apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveState {
    pub key_id: Option<String>,
    pub version: u64,
}

/// A prepared `identity_device_binding_set` — the frozen world the dialog
/// describes and the apply must still find.
#[derive(Debug, Clone)]
pub struct BindingSetPlan {
    pub scope: String,
    pub device_id: String,
    /// The registered key the device will be bound to.
    pub target: IdentityKeyEntry,
    /// The key the device uses NOW — the explicit binding's key when bound,
    /// else the key it follows (a first bind must show what is being
    /// switched away from, not "nothing"; desktop codex r2 F5).
    pub current: Option<IdentityKeyEntry>,
    pub old_binding: Option<OldBinding>,
    pub old_effective: EffectiveState,
}

/// A prepared `identity_device_binding_clear`.
#[derive(Debug, Clone)]
pub struct BindingClearPlan {
    pub scope: String,
    pub device_id: String,
    pub old_binding: OldBinding,
    /// The bound key's entry (what the dialog shows as the current key).
    pub current: IdentityKeyEntry,
    pub old_effective: EffectiveState,
    /// The key the device falls back to after the clear (the follower
    /// identity — explicit default or the lone entry).
    pub follow: Option<IdentityKeyEntry>,
}

/// What a default switch targets.
#[derive(Debug, Clone)]
pub enum DefaultKeyTarget {
    /// Switch the explicit default to this registered key.
    SwitchTo(IdentityKeyEntry),
    /// Drop the explicit default marker and re-root to the single-key
    /// implicit state — only legal while exactly one entry is registered;
    /// the approval showed that lone entry and the apply re-checks it.
    RerootToLone { lone: IdentityKeyEntry },
}

/// A prepared `identity_default_key_set`.
#[derive(Debug, Clone)]
pub struct DefaultKeyPlan {
    pub target: DefaultKeyTarget,
    pub old_default: Option<String>,
    pub old_default_version: u64,
    /// The old default's entry (display-only — the apply re-checks keyId and
    /// version; a dangling default cannot pass validate_invariants anyway).
    pub old_default_entry: Option<IdentityKeyEntry>,
}

/// The explicit binding row for (scope, device), if any.
fn explicit_binding(store: &RegistryStore, scope: &str, device_id: &str) -> Option<OldBinding> {
    store
        .bindings
        .get(scope)
        .and_then(|devices| devices.get(device_id))
        .map(|entry| OldBinding {
            key_id: entry["key_id"].as_str().unwrap_or_default().to_string(),
            version: entry["binding_version"].as_u64().unwrap_or(0),
        })
}

/// Prepare a `set`. Validates the scope/deviceId shape (shared registry
/// fns) and that the target keyId is registered — a bad request must fail
/// BEFORE any dialog. Read-only: no disk write happens at plan time, so a
/// declined confirmation leaves the store byte-identical.
pub fn plan_binding_set(
    store: &RegistryStore,
    scope: &str,
    device_id: &str,
    key_id: &str,
) -> RegistryResult<BindingSetPlan> {
    registry::validate_scope(scope)?;
    registry::validate_device_id(device_id)?;
    let target = store
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .cloned()
        .ok_or_else(|| crate::error::IDENTITY_KEY_NOT_FOUND.to_string())?;
    let old_binding = explicit_binding(store, scope, device_id);
    let (eff_key, eff_version) = registry::effective_binding(store, scope, device_id);
    let old_effective = EffectiveState {
        key_id: eff_key,
        version: eff_version,
    };
    let current = old_binding
        .as_ref()
        .and_then(|b| store.keys.iter().find(|k| k.key_id == b.key_id))
        .or_else(|| {
            old_effective
                .key_id
                .as_deref()
                .and_then(|id| store.keys.iter().find(|k| k.key_id == id))
        })
        .cloned();
    Ok(BindingSetPlan {
        scope: scope.to_string(),
        device_id: device_id.to_string(),
        target,
        current,
        old_binding,
        old_effective,
    })
}

/// Prepare a `clear`. `Ok(None)` = nothing bound: no dialog, no mutation,
/// no broadcast (desktop no-op semantics). The scope/deviceId shape is
/// validated first so a malformed request can never masquerade as a no-op.
pub fn plan_binding_clear(
    store: &RegistryStore,
    scope: &str,
    device_id: &str,
) -> RegistryResult<Option<BindingClearPlan>> {
    registry::validate_scope(scope)?;
    registry::validate_device_id(device_id)?;
    let Some(old_binding) = explicit_binding(store, scope, device_id) else {
        return Ok(None);
    };
    let current = store
        .keys
        .iter()
        .find(|k| k.key_id == old_binding.key_id)
        .cloned()
        .ok_or_else(|| crate::error::IDENTITY_KEY_NOT_FOUND.to_string())?;
    let (eff_key, eff_version) = registry::effective_binding(store, scope, device_id);
    let follow = registry::follower_key_id(store)
        .and_then(|id| store.keys.iter().find(|k| k.key_id == id).cloned());
    Ok(Some(BindingClearPlan {
        scope: scope.to_string(),
        device_id: device_id.to_string(),
        old_binding,
        current,
        old_effective: EffectiveState {
            key_id: eff_key,
            version: eff_version,
        },
        follow,
    }))
}

/// Prepare a default switch. `key_id: None` re-roots to the single-key
/// implicit state — only legal while at most one key is registered.
pub fn plan_default_key_set(
    store: &RegistryStore,
    key_id: Option<&str>,
) -> RegistryResult<DefaultKeyPlan> {
    let target = match key_id {
        Some(id) => DefaultKeyTarget::SwitchTo(
            store
                .keys
                .iter()
                .find(|k| k.key_id == id)
                .cloned()
                .ok_or_else(|| crate::error::IDENTITY_KEY_NOT_FOUND.to_string())?,
        ),
        None => {
            if store.keys.len() > 1 {
                return Err(
                    "identity registry invariant violated: multiple keys with no default"
                        .to_string(),
                );
            }
            DefaultKeyTarget::RerootToLone {
                lone: store
                    .keys
                    .first()
                    .cloned()
                    .ok_or_else(|| crate::error::IDENTITY_KEY_NOT_FOUND.to_string())?,
            }
        }
    };
    Ok(DefaultKeyPlan {
        target,
        old_default: store.default_key_id.clone(),
        old_default_version: store.default_version,
        old_default_entry: store
            .default_key_id
            .as_ref()
            .and_then(|id| store.keys.iter().find(|k| k.key_id == *id).cloned()),
    })
}

/// The stable refusal when the apply finds a world the approval did not
/// describe (P1-1).
fn stale_refusal() -> String {
    crate::error::identity_error(
        crate::error::IDENTITY_BINDING_CHANGED,
        "the registry changed since the confirmation — retry",
    )
}

/// Guard shared by every apply with a named target: the entry must still be
/// registered under that keyId AND hold the exact public key the approval
/// showed (validate_invariants re-derives keyId from the pubkey, so a swap
/// is already unreachable through a valid store — this is the same
/// defense-in-depth the desktop apply carries).
fn target_entry_unchanged(store: &RegistryStore, target: &IdentityKeyEntry) -> RegistryResult<()> {
    match store.keys.iter().find(|k| k.key_id == target.key_id) {
        Some(entry) => {
            let registered = ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh)
                .map_err(|e| format!("key_file_invalid: registered public key unparsable: {e}"))?;
            let approved = ssh_key::PublicKey::from_openssh(&target.pubkey_ssh)
                .map_err(|e| format!("key_file_invalid: approved public key unparsable: {e}"))?;
            if !registry::same_public_key(&registered, &approved) {
                return Err(stale_refusal());
            }
            Ok(())
        }
        None => Err(crate::error::IDENTITY_KEY_NOT_FOUND.to_string()),
    }
}

/// The (scope, device) world guard: the live explicit binding AND the live
/// effective identity must equal what the approval saw.
fn binding_world_unchanged(
    store: &RegistryStore,
    scope: &str,
    device_id: &str,
    old_binding: Option<&OldBinding>,
    old_effective: &EffectiveState,
) -> bool {
    if explicit_binding(store, scope, device_id).as_ref() != old_binding {
        return false;
    }
    let (live_key, live_version) = registry::effective_binding(store, scope, device_id);
    (live_key, live_version) == (old_effective.key_id.clone(), old_effective.version)
}

/// Apply an approved `set` — the whole transaction runs under the
/// identity-store write lock (contract b2b §2): re-read, re-validate, mutate
/// (shared `set_binding` — monotonic version +1), write. Returns the new
/// binding version. Refuses `identity_binding_changed` on any drift; a
/// refusal writes nothing.
pub fn apply_binding_set(root: &Path, plan: &BindingSetPlan) -> RegistryResult<u64> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    target_entry_unchanged(&store, &plan.target)?;
    if !binding_world_unchanged(
        &store,
        &plan.scope,
        &plan.device_id,
        plan.old_binding.as_ref(),
        &plan.old_effective,
    ) {
        return Err(stale_refusal());
    }
    let version = registry::set_binding(
        &mut store,
        &plan.scope,
        &plan.device_id,
        &plan.target.key_id,
    )?;
    crate::identity_keystore::write_store(root, &store)?;
    Ok(version)
}

/// Apply an approved `clear`. Same lock/re-read/validate discipline; the
/// shared `clear_binding` moves the device counter ABOVE everything it has
/// observed, so snapshots from the binding period can never validate again.
pub fn apply_binding_clear(root: &Path, plan: &BindingClearPlan) -> RegistryResult<u64> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    if !binding_world_unchanged(
        &store,
        &plan.scope,
        &plan.device_id,
        Some(&plan.old_binding),
        &plan.old_effective,
    ) {
        return Err(stale_refusal());
    }
    let version = registry::clear_binding(&mut store, &plan.scope, &plan.device_id)?;
    crate::identity_keystore::write_store(root, &store)?;
    Ok(version)
}

/// Apply an approved default switch. `set_default_key` bumps the default
/// version AND every known device counter (re-versioning followers in every
/// scope and explicitly bound devices alike); the re-root arm does the same
/// via `bump_default_version` directly.
pub fn apply_default_key_set(root: &Path, plan: &DefaultKeyPlan) -> RegistryResult<()> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    if store.default_key_id != plan.old_default || store.default_version != plan.old_default_version
    {
        return Err(stale_refusal());
    }
    match &plan.target {
        DefaultKeyTarget::SwitchTo(target) => {
            target_entry_unchanged(&store, target)?;
            registry::set_default_key(&mut store, &target.key_id)?;
        }
        DefaultKeyTarget::RerootToLone { lone } => {
            // The approval showed the LONE entry the re-root falls back to;
            // the store must still resolve to exactly that identity or the
            // null approval would act on a different key (desktop codex
            // round 4, finding 2).
            target_entry_unchanged(&store, lone)?;
            if store.keys.len() > 1 {
                return Err(
                    "identity registry invariant violated: multiple keys with no default"
                        .to_string(),
                );
            }
            store.default_key_id = None;
            registry::bump_default_version(&mut store);
        }
    }
    crate::identity_keystore::write_store(root, &store)?;
    Ok(())
}

/// Display fingerprint for the dialog (falls back to the raw line only if
/// the registered pubkey somehow fails to parse).
fn display_fingerprint(entry: &IdentityKeyEntry) -> String {
    entry_fingerprint(entry).unwrap_or_else(|_| entry.pubkey_ssh.clone())
}

/// The set dialog body — the desktop `binding_change_fields` info set as
/// plain text (system dialogs have no field grid): scope, device, the key
/// in use now, the new binding key, and the change kind.
pub fn binding_set_dialog_message(plan: &BindingSetPlan, zh: bool) -> String {
    let current = plan
        .current
        .as_ref()
        .map(display_fingerprint)
        .unwrap_or_else(|| {
            if zh {
                "（无）".to_string()
            } else {
                "(none)".to_string()
            }
        });
    let target = display_fingerprint(&plan.target);
    let (kind_zh, kind_en) = if plan.old_binding.is_some() {
        ("替换现有绑定", "replace existing binding")
    } else {
        ("首次绑定", "first binding")
    };
    if zh {
        format!(
            "是否批准此设备的连接密钥绑定更改？\n\n范围：{}\n设备：{}\n当前密钥指纹：{current}\n新绑定密钥指纹：{target}\n操作：{kind_zh}",
            plan.scope, plan.device_id
        )
    } else {
        format!(
            "Approve this device key binding change?\n\nScope: {}\nDevice: {}\nCurrent key fingerprint: {current}\nNew binding key fingerprint: {target}\nChange: {kind_en}",
            plan.scope, plan.device_id
        )
    }
}

/// The clear dialog body — includes the bound key AND the key the device
/// falls back to after the clear (the follower identity).
pub fn binding_clear_dialog_message(plan: &BindingClearPlan, zh: bool) -> String {
    let bound = display_fingerprint(&plan.current);
    let follow = plan
        .follow
        .as_ref()
        .map(display_fingerprint)
        .unwrap_or_else(|| {
            if zh {
                "（无）".to_string()
            } else {
                "(none)".to_string()
            }
        });
    if zh {
        format!(
            "是否解除此设备的专用密钥绑定？解除后该设备将跟随全局默认密钥。\n\n范围：{}\n设备：{}\n当前绑定密钥指纹：{bound}\n解除后跟随密钥指纹：{follow}",
            plan.scope, plan.device_id
        )
    } else {
        format!(
            "Remove this device's dedicated key binding? The device will follow the global default key afterwards.\n\nScope: {}\nDevice: {}\nBound key fingerprint: {bound}\nKey to follow after clearing: {follow}",
            plan.scope, plan.device_id
        )
    }
}

/// The default-switch dialog body — names the old and the new default and
/// that every device without a dedicated binding is affected (contract b2b
/// §4 全局默认切换).
pub fn default_key_dialog_message(plan: &DefaultKeyPlan, zh: bool) -> String {
    let old = plan
        .old_default_entry
        .as_ref()
        .map(display_fingerprint)
        .unwrap_or_else(|| {
            if zh {
                "（无）".to_string()
            } else {
                "(none)".to_string()
            }
        });
    match &plan.target {
        DefaultKeyTarget::SwitchTo(target) => {
            let target = display_fingerprint(target);
            if zh {
                format!(
                    "是否切换全局默认密钥？所有未设置专用绑定的设备都会改用新默认密钥。\n\n当前默认密钥指纹：{old}\n新默认密钥指纹：{target}"
                )
            } else {
                format!(
                    "Switch the global default key? Every device without a dedicated binding will use the new default.\n\nCurrent default key fingerprint: {old}\nNew default key fingerprint: {target}"
                )
            }
        }
        DefaultKeyTarget::RerootToLone { lone } => {
            let lone = display_fingerprint(lone);
            if zh {
                format!(
                    "是否取消显式默认密钥（回到单密钥模式）？未设置专用绑定的设备将跟随该密钥。\n\n当前默认密钥指纹：{old}\n单密钥模式密钥指纹：{lone}"
                )
            } else {
                format!(
                    "Drop the explicit default key (back to single-key mode)? Devices without a dedicated binding will follow this key.\n\nCurrent default key fingerprint: {old}\nSingle-key mode key fingerprint: {lone}"
                )
            }
        }
    }
}

// ─── registry view (camelCase, the omta capability probe shape) ───────────────

/// The full registry view for omta (the `identity_key_registry` command —
/// the capability probe anchor: on older omtn the command is absent and
/// omta reads "multi-key not available").
pub fn registry_view(root: &Path, slots: &UnlockSlots) -> RegistryResult<RegistryView> {
    let store = registry_snapshot(root)?;
    Ok(shared::registry_view(&store, |entry| shared::KeyStatus {
        source: "explicit",
        encrypted: key_file_is_container(&crate::identity_keystore::key_file_path(
            root,
            &entry.key_id,
        )),
        unlocked: slots.is_unlocked(&entry.key_id),
    }))
}

// ---------------------------------------------------------------------------
// Key lifecycle commands (gitea#5 B2-b step 6, contract b2b §3/§4)
//
// generate / import / remove / set_protection cores, the reset rework and
// the export/import extensions. Command flow = the step-4 discipline:
// PLAN (everything the dialog will show, validation BEFORE any dialog) →
// system-dialog confirm → APPLY (the only writer: identity-store write lock,
// re-read, re-validate, mutate, ONE atomic store write). The generate/import
// plans carry the key material itself — one invocation generates, confirms
// and applies, so what lands on disk is exactly what the fingerprint named.
// ---------------------------------------------------------------------------

/// The `protect` payload of generate/import/set_protection (contract b2b
/// §3): exactly one arm — `{passphrase}` seals a container, `{noneExplicit:
/// true}` stores plaintext. Storing a key unprotected must be an EXPLICIT
/// choice (the omta `identity_unprotected_confirm` precedent), never a
/// default.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectParams {
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub none_explicit: bool,
}

impl ProtectParams {
    /// Resolve to the storage form: `Ok(Some(passphrase))` = protected
    /// container, `Ok(None)` = explicitly unprotected. Anything else is a
    /// bad request and fails before any key exists or dialog opens.
    pub fn resolve(&self) -> RegistryResult<Option<String>> {
        match (&self.passphrase, self.none_explicit) {
            (Some(_), true) => Err(
                "invalid protect: choose either passphrase or noneExplicit, not both".to_string(),
            ),
            (Some(p), false) if p.is_empty() => {
                Err("invalid protect: passphrase must not be empty".to_string())
            }
            (Some(p), false) => Ok(Some(p.clone())),
            (None, true) => Ok(None),
            (None, false) => {
                Err("invalid protect: choose either passphrase or noneExplicit".to_string())
            }
        }
    }
}

/// Run the idempotent legacy-pem migration (contract b2b §4: BEFORE any
/// generation path) outside any held lock — plan and apply halves both start
/// here. The only unmigrated window in practice is the first boot session
/// (the boot hook migrates before anything else on every later boot).
fn ensure_migrated(root: &Path, pem_path: &Path) -> RegistryResult<()> {
    crate::identity_keystore::migrate_legacy_identity_pem(root, pem_path).map(|_| ())
}

/// Comment shape shared with `set_identity_comment`: no line breaks (the
/// authorized_keys trailing field must not escape its line), ≤128 chars,
/// trimmed; `None` normalizes to `""`.
fn sanitize_comment(comment: Option<&str>) -> RegistryResult<String> {
    let trimmed = comment.unwrap_or_default().trim();
    if trimmed.contains(['\n', '\r']) {
        return Err("identity comment must not contain newlines".to_string());
    }
    if trimmed.chars().count() > 128 {
        return Err("identity comment too long".to_string());
    }
    Ok(trimmed.to_string())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The registered entry for `key_id`, or the stable `identity_key_not_found`.
fn entry_of(store: &RegistryStore, key_id: &str) -> RegistryResult<IdentityKeyEntry> {
    store
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .cloned()
        .ok_or_else(|| crate::error::IDENTITY_KEY_NOT_FOUND.to_string())
}

/// The (scope, device) pairs whose explicit binding references `key_id`.
fn bindings_referencing(store: &RegistryStore, key_id: &str) -> Vec<(String, String)> {
    store
        .bindings
        .iter()
        .flat_map(|(scope, devices)| {
            devices
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys())
                .filter_map(|device| {
                    let bound = devices.as_object().unwrap()[device]["key_id"].as_str()?;
                    (bound == key_id).then(|| (scope.clone(), device.clone()))
                })
        })
        .collect()
}

/// Refuse while any device binding still references the key — the reset and
/// import-replace refusal (裁决②: they replace/destroy the DEFAULT key, which
/// must not strand a bound device on a key that is about to vanish).
fn refuse_if_bound(store: &RegistryStore, key_id: &str) -> RegistryResult<()> {
    let bound = bindings_referencing(store, key_id);
    if bound.is_empty() {
        return Ok(());
    }
    Err(format!(
        "identity_key_in_use: {} device binding(s) still reference the default key — clear them first",
        bound.len()
    ))
}

fn read_key_file(root: &Path, key_id: &str) -> RegistryResult<Vec<u8>> {
    std::fs::read(crate::identity_keystore::key_file_path(root, key_id))
        .map_err(|e| format!("key_file_unavailable: failed to read the registered key file: {e}"))
}

/// The key file bytes for `identity` in the requested form: a sealed
/// container (Argon2id + AES-256-GCM, AAD-bound to the keyId and public key,
/// contract b2b §1) or the plaintext PKCS#8 PEM.
fn key_file_bytes(
    identity: &Identity,
    passphrase: Option<&str>,
    key_id: &str,
) -> RegistryResult<Vec<u8>> {
    match passphrase {
        Some(passphrase) => {
            let der = identity
                .to_pkcs8_der()
                .map_err(|e| format!("pkcs8 encode failed: {e}"))?;
            crate::identity_container::encrypt(
                passphrase,
                &der,
                key_id,
                &identity.public_key_bytes(),
            )
            .map_err(|e| e.to_string())
        }
        None => Ok(identity
            .to_pkcs8_pem()
            .map_err(|e| e.to_string())?
            .into_bytes()),
    }
}

/// Register `identity` in `store` (memory) and persist its key file — the
/// shared first half of every registration transaction. NO store write and
/// NO invariant fixups: the caller assembles its whole transaction in memory
/// first (a crash must never leave a half-applied multi-step mutation like
/// reset's re-rooting), then writes once.
fn register_key_in_store(
    root: &Path,
    store: &mut RegistryStore,
    identity: &Identity,
    passphrase: Option<&str>,
    comment: &str,
) -> RegistryResult<(String, Option<String>)> {
    let key_id = crate::identity_keystore::key_id_of(identity);
    // codex r3-m P2: re-registering a keyId revokes an expired stale-pem
    // evidence naming it — the key is back, the old "destroyed" evidence
    // must not survive a later registry rollback. codex r4 P2：撤销不再有
    // 单独步骤——注册表写入的注入层执行「登记即撤销」（记账条目随本次
    // 提交消失，write_store_with_markers_and_retired_ops）。
    registry::register_entry(
        store,
        IdentityKeyEntry {
            key_id: key_id.clone(),
            path: None, // mobile: no external path concept (b2b §2)
            pubkey_ssh: crate::identity_keystore::pubkey_ssh_line(identity),
            comment: comment.to_string(),
            created_at: now_secs(),
        },
    )?;
    let key_dir_unconfirmed = crate::identity_keystore::write_key_file(
        root,
        &key_id,
        &key_file_bytes(identity, passphrase, &key_id)?,
    )?;
    Ok((key_id, key_dir_unconfirmed))
}

/// The single atomic store write closing a registration transaction: markers
/// updated in the same write; if the write fails, the just-written key file
/// is removed again (an unreferenced orphan is inert, but a refused
/// transaction should not litter).
fn write_registered_store(
    root: &Path,
    store: &RegistryStore,
    new_key_id: &str,
    protected: bool,
) -> RegistryResult<()> {
    let mut markers = crate::identity_keystore::read_protected_markers(root)?;
    if protected {
        markers.insert(new_key_id.to_string(), true);
    }
    let res = crate::identity_keystore::write_store_with_markers(root, store, &markers);
    if let Err(e) = &res {
        let _ = crate::identity_keystore::delete_key_file(root, new_key_id);
        return Err(e.clone());
    }
    // codex r3-n P1: nothing here depends on the new state, so an unconfirmed
    // directory sync only logs (the next confirmed write to this directory
    // re-runs the sync).
    if let crate::identity_keystore::AtomicWriteOutcome::RenamedDurabilityUnconfirmed(reason) =
        res.as_ref().unwrap()
    {
        tracing::warn!("identity registry: in place but directory sync unconfirmed ({reason})");
    }
    Ok(())
}

/// The implicit-default fixup shared by the generate/import applies: adding
/// a second key to the implicit lone-key state forces an explicit default
/// (invariant) — keep the PREVIOUS effective identity as that default, so
/// registering a key never re-roots anyone (`previous_effective` is read
/// BEFORE the registration). The no-bump pin: the effective binding of every
/// follower is unchanged (same key, same version), so pre-registration page
/// snapshots must stay valid — a version bump here was reported to the user
/// as `identity_binding_changed` right after a successful import.
fn fix_implicit_default(
    store: &mut RegistryStore,
    previous_effective: Option<String>,
) -> RegistryResult<()> {
    if store.default_key_id.is_none() && store.keys.len() > 1 {
        let previous = previous_effective.ok_or_else(|| {
            "identity registry invariant violated: multiple keys with no default".to_string()
        })?;
        registry::set_default_key_no_bump(store, &previous)?;
    }
    Ok(())
}

/// A prepared `identity_key_generate`.
#[derive(Debug)]
pub struct KeyGeneratePlan {
    pub identity: Identity,
    pub key_id: String,
    /// SSH fingerprint — the dialog's naming of the new key.
    pub fingerprint: String,
    pub comment: String,
    /// Sealing passphrase (`None` = the explicitly-confirmed plaintext form).
    pub passphrase: Option<String>,
    /// The unprotected arm MUST pass a confirmation (`identity_unprotected_
    /// confirm` precedent, contract b2b §3 — no new confirm kind); the
    /// protected arm only ADDS a key and re-roots nothing, so no dialog.
    pub needs_confirm: bool,
}

pub fn plan_key_generate(
    root: &Path,
    pem_path: &Path,
    comment: Option<&str>,
    protect: &ProtectParams,
) -> RegistryResult<KeyGeneratePlan> {
    let passphrase = protect.resolve()?;
    let comment = sanitize_comment(comment)?;
    ensure_migrated(root, pem_path)?;
    let identity = Identity::generate_for(IdentitySignatureAlgorithm::EcdsaP384Sha384);
    let key_id = crate::identity_keystore::key_id_of(&identity);
    Ok(KeyGeneratePlan {
        fingerprint: identity.ssh_fingerprint(),
        needs_confirm: passphrase.is_none(),
        identity,
        key_id,
        comment,
        passphrase,
    })
}

/// Apply an approved (or dialog-free) generation. Write-lock + re-read +
/// register + single atomic write.
pub fn apply_key_generate(
    root: &Path,
    pem_path: &Path,
    plan: &KeyGeneratePlan,
) -> RegistryResult<String> {
    ensure_migrated(root, pem_path)?;
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    let previous_effective = registry::follower_key_id(&store);
    let (key_id, _key_dir_unconfirmed) = register_key_in_store(
        root,
        &mut store,
        &plan.identity,
        plan.passphrase.as_deref(),
        &plan.comment,
    )?;
    fix_implicit_default(&mut store, previous_effective)?;
    registry::validate_invariants(&store)?;
    write_registered_store(root, &store, &key_id, plan.passphrase.is_some())?;
    Ok(key_id)
}

/// A prepared `identity_key_import` — imports are ALWAYS new keys (never
/// overwrite, contract b2b §3) and ALWAYS show the imported key's
/// fingerprint before anything is registered.
#[derive(Debug)]
pub struct KeyImportPlan {
    pub identity: Identity,
    pub key_id: String,
    pub fingerprint: String,
    pub comment: String,
    pub passphrase: Option<String>,
}

pub use crate::identity_key::parse_pem_or_jwk;

/// `protect: None` (the documented optional shape) defaults to the plaintext
/// form — the import dialog carries the unprotected warning for it.
/// `passphrase` only unseals an encrypted OpenSSH arm during parsing; the
/// registration protection stays the `protect` parameter's business.
pub fn plan_key_import(
    root: &Path,
    pem_path: &Path,
    pem_or_jwk: &str,
    comment: Option<&str>,
    protect: Option<&ProtectParams>,
    passphrase: Option<&str>,
) -> RegistryResult<KeyImportPlan> {
    let identity = parse_pem_or_jwk(pem_or_jwk, passphrase)?;
    let passphrase = match protect {
        Some(p) => p.resolve()?,
        None => None,
    };
    let comment = sanitize_comment(comment)?;
    ensure_migrated(root, pem_path)?;
    let store = registry_snapshot(root)?;
    let key_id = crate::identity_keystore::key_id_of(&identity);
    if store.keys.iter().any(|k| k.key_id == key_id) {
        return Err(format!(
            "identity_key_already_registered: key {key_id} is already registered — import never overwrites"
        ));
    }
    Ok(KeyImportPlan {
        fingerprint: identity.ssh_fingerprint(),
        identity,
        key_id,
        comment,
        passphrase,
    })
}

pub fn apply_key_import(
    root: &Path,
    pem_path: &Path,
    plan: &KeyImportPlan,
) -> RegistryResult<String> {
    ensure_migrated(root, pem_path)?;
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    // The duplicate check re-runs UNDER the lock: two concurrent imports of
    // the same key must not both register.
    if store.keys.iter().any(|k| k.key_id == plan.key_id) {
        return Err(format!(
            "identity_key_already_registered: key {} is already registered — import never overwrites",
            plan.key_id
        ));
    }
    let previous_effective = registry::follower_key_id(&store);
    let (key_id, _key_dir_unconfirmed) = register_key_in_store(
        root,
        &mut store,
        &plan.identity,
        plan.passphrase.as_deref(),
        &plan.comment,
    )?;
    fix_implicit_default(&mut store, previous_effective)?;
    registry::validate_invariants(&store)?;
    write_registered_store(root, &store, &key_id, plan.passphrase.is_some())?;
    Ok(key_id)
}

/// A prepared `identity_key_remove`.
#[derive(Debug, Clone)]
pub struct KeyRemovePlan {
    pub key_id: String,
    pub fingerprint: String,
    pub comment: String,
}

/// Refuses BEFORE any dialog while the key is still referenced: by any
/// device binding, or as the effective default (the explicit default, or the
/// implicit lone entry — deleting the only key would silently re-root the
/// identity to the legacy pem; `reset_identity` is the flow for that).
pub fn plan_key_remove(store: &RegistryStore, key_id: &str) -> RegistryResult<KeyRemovePlan> {
    let entry = entry_of(store, key_id)?;
    let bound = bindings_referencing(store, key_id);
    if !bound.is_empty() {
        return Err(format!(
            "identity_key_in_use: {} device binding(s) still reference this key — clear them first",
            bound.len()
        ));
    }
    let is_effective_default = store.default_key_id.as_deref() == Some(key_id)
        || (store.default_key_id.is_none() && store.keys.len() == 1);
    if is_effective_default {
        return Err(
            "identity_default_key_in_use: this key is the effective default — switch the default or reset the identity first"
                .to_string(),
        );
    }
    Ok(KeyRemovePlan {
        key_id: key_id.to_string(),
        fingerprint: display_fingerprint(&entry),
        comment: entry.comment.clone(),
    })
}

/// Apply an approved removal: registry removal (re-validated under the
/// lock), marker cleanup, key file deletion, unlock slot eviction.
/// `pem_path` is the legacy `identity.pem` location — if it holds the key
/// being destroyed, the apply leaves the stale-pem marker for the boot scan
/// (issue #16 W5-09 codex r1: an explicit removal is the evidence the scan
/// needs; it never infers intent from a missing registry entry).
pub fn apply_key_remove(
    root: &Path,
    pem_path: &Path,
    plan: &KeyRemovePlan,
    slots: &UnlockSlots,
) -> RegistryResult<()> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    plan_key_remove(&store, &plan.key_id)?; // P1-1: the under-lock re-check
    // codex r3-m P2: the retirement evidence cannot drift from the commit —
    // codex r4 P2：证据（arm_pem_retirement 改内存 ops）随注册表**同一次
    // 原子写**提交；arm 本身只是内存操作，失败点只剩注册表写入，所以
    // 「删除成功返回」与「证据已提交」不可能再分开。
    // codex r5 P1：旧 key 文件的延后清理与授权同一提交——arm 时记下旧
    // 文件实例（inode/长度/修改时间），随本笔记账一起进表；提交后由
    // commit_registry_locked 的公共钩子消费（消费前过全套确认 + 实例
    // 比对，同名路径上的新实例不会误删）。
    let mut retired_ops = crate::identity_keystore::read_pem_retired_ops(root)?;
    crate::identity_keystore::arm_pem_retirement(
        &mut retired_ops,
        pem_path,
        &plan.key_id,
        "remove",
    );
    let mut retire_todo = crate::identity_keystore::read_key_retire_todo(root)?;
    // codex r6 P2：旧文件实例取不到（权限/瞬时 I/O）→ 这里 Err，注册表条目
    // 尚未移除、没有提交——恢复后可重试。只有明确的 NotFound 才允许「无待办」。
    crate::identity_keystore::arm_key_retire_todo(
        &mut retire_todo,
        root,
        &plan.key_id,
        "remove",
    )?;
    registry::remove_entry(&mut store, &plan.key_id)?;
    // codex r4 P2：删除未绑定、非默认的钥不改变任何设备的生效身份——
    // 不再推进 default_version / 设备计数（r3-n 曾把删除当 effective-
    // identity 事件整体 bump，令无关页面的旧快照报 identity_binding_
    // changed）。删除的提交依据 = 上面的注册表自带记账，不需要版本推进。
    registry::validate_invariants(&store)?;
    let mut markers = crate::identity_keystore::read_protected_markers(root)?;
    markers.remove(&plan.key_id); // the marker dies with the key
    // codex r5 6(a)：旧 key 文件的清理不再有绕过确认的立即路径——提交后
    // 由公共钩子按 confirm_keystore_state_confirmed + 文件实例消费；确认
    // 不明就留在表待办里，故障消失后的下一次消费再清。
    crate::identity_keystore::commit_registry_locked(
        root,
        &store,
        &markers,
        &retired_ops,
        &retire_todo,
    )?;
    slots.evict(&plan.key_id);
    Ok(())
}

/// A prepared `identity_key_set_comment` (issue #13: the imported-key
/// "Unnamed" dead end — the registry had no rename path).
#[derive(Debug, Clone)]
pub struct KeyCommentPlan {
    pub key_id: String,
    pub comment: String,
}

/// Rename a registered key's DISPLAY comment. Display-only by design:
/// no version bump (`validate_snapshot` keeps passing — the effective
/// key never changes, so no in-flight operation is invalidated), no
/// fingerprint change, no native dialog (not a trust-anchor mutation —
/// the key material and every binding stay byte-identical).
pub fn plan_key_set_comment(
    store: &RegistryStore,
    key_id: &str,
    comment: Option<&str>,
) -> RegistryResult<KeyCommentPlan> {
    entry_of(store, key_id)?; // refuses an unregistered keyId
    Ok(KeyCommentPlan {
        key_id: key_id.to_string(),
        comment: sanitize_comment(comment)?,
    })
}

/// Apply the rename: keyId re-checked under the lock, invariants
/// re-validated, ONE atomic store write. Markers are untouched — the
/// protection state (and therefore the marker set) cannot change here.
pub fn apply_key_set_comment(root: &Path, plan: &KeyCommentPlan) -> RegistryResult<()> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    plan_key_set_comment(&store, &plan.key_id, Some(&plan.comment))?; // under-lock re-check
    let entry = store
        .keys
        .iter_mut()
        .find(|k| k.key_id == plan.key_id)
        .expect("plan_key_set_comment validated the keyId");
    entry.comment = plan.comment.clone();
    registry::validate_invariants(&store)?;
    let markers = crate::identity_keystore::read_protected_markers(root)?;
    // codex r4 P2 的「下一次确认写入后补做」自 r3-p 起不再手工接线：
    // write_store_with_markers 走 commit_registry_locked，每笔注册表事务
    // 的公共收口自带待办补做（持锁版本）。补做内部的全套前置确认
    // （confirm_keystore_state_confirmed）决定是否真的清理：同步仍未确认
    // 时待办原样保留。rename 已落、目录同步未确认的写入
    // （RenamedDurabilityUnconfirmed）也进来跑——瞬时故障在这里被补同步
    // 收敛，持续失败则保留待办。
    crate::identity_keystore::write_store_with_markers(root, &store, &markers)?;
    Ok(())
}

/// Which way `identity_key_set_protection` moves a key.
#[derive(Debug)]
pub enum ProtectionChange {
    /// Seal — or re-seal with a new passphrase. A strengthening: no dialog.
    Seal { passphrase: String },
    /// Strip to plaintext. A protection downgrade on an existing key:
    /// confirm kind `identity-key-protection-off` (contract b2b §3).
    Strip,
}

#[derive(Debug)]
pub struct KeyProtectionPlan {
    pub key_id: String,
    pub fingerprint: String,
    pub change: ProtectionChange,
}

// The container tag binds the registered public key. Verify the decrypted
// private key derives that same public key before publishing an unlock slot.
fn decrypt_registered_identity(
    entry: &IdentityKeyEntry,
    key_file_bytes: &[u8],
    passphrase: &str,
) -> RegistryResult<Identity> {
    let pubkey_raw = entry_pubkey_raw(entry)?;
    let der = crate::identity_container::decrypt(
        key_file_bytes,
        passphrase,
        &entry.key_id,
        &pubkey_raw,
    )
    .map_err(|e| e.to_string())?;
    let identity = Identity::from_pkcs8_der(&der)
        .map_err(|e| {
            format!("key_file_invalid: decrypted container is not a PKCS#8 key: {e}")
        })?;
    if identity.public_key_bytes() != pubkey_raw {
        return Err(
            "key_file_invalid: decrypted key does not match the registered public key"
                .to_string(),
        );
    }
    Ok(identity)
}

/// Load the private key a registered entry names, proving either the current
/// passphrase (container form) or that the plaintext file still holds the
/// registered key. Shared by the set-protection fail-fast plan check and its
/// apply (the apply re-runs everything under the lock).
fn load_private_key(
    entry: &IdentityKeyEntry,
    key_file_bytes: &[u8],
    current_passphrase: Option<&str>,
) -> RegistryResult<Identity> {
    if crate::identity_container::is_container(key_file_bytes) {
        let passphrase = current_passphrase.ok_or_else(|| {
            crate::error::identity_error(
                crate::error::PASSPHRASE_REQUIRED,
                "the current passphrase is required to change this key's protection",
            )
        })?;
        decrypt_registered_identity(entry, key_file_bytes, passphrase)
    } else {
        let identity = identity_from_pem_bytes(key_file_bytes)?;
        if crate::identity_keystore::key_id_of(&identity) != entry.key_id {
            return Err(crate::error::identity_error(
                crate::error::IDENTITY_KEY_CHANGED,
                &format!(
                    "the registered key file no longer matches its keyId ({})",
                    entry.key_id
                ),
            ));
        }
        Ok(identity)
    }
}

/// `Ok(None)` = the key is already plaintext and Strip was requested: no
/// dialog, no mutation, no broadcast (the clear-command no-op precedent).
pub fn plan_key_set_protection(
    root: &Path,
    store: &RegistryStore,
    key_id: &str,
    protect: &ProtectParams,
    current_passphrase: Option<&str>,
) -> RegistryResult<Option<KeyProtectionPlan>> {
    let entry = entry_of(store, key_id)?;
    let bytes = read_key_file(root, key_id)?;
    reconcile_protected_marker(root, &entry)?;
    let fingerprint = display_fingerprint(&entry);
    match protect.resolve()? {
        Some(passphrase) => {
            // Fail fast: prove possession of the current passphrase (or that
            // the plaintext file still parses to the registered key) BEFORE
            // any dialog — an approval must never be strandable.
            load_private_key(&entry, &bytes, current_passphrase)?;
            Ok(Some(KeyProtectionPlan {
                key_id: key_id.to_string(),
                fingerprint,
                change: ProtectionChange::Seal { passphrase },
            }))
        }
        None => {
            if !crate::identity_container::is_container(&bytes) {
                return Ok(None);
            }
            load_private_key(&entry, &bytes, current_passphrase)?;
            Ok(Some(KeyProtectionPlan {
                key_id: key_id.to_string(),
                fingerprint,
                change: ProtectionChange::Strip,
            }))
        }
    }
}

/// Apply an approved protection change. The apply re-reads the file under
/// the lock and re-decrypts — the bytes written are the bytes it verified,
/// never something decrypted before the dialog opened. The unlock slot
/// survives: protection governs the COLD load; a key already verified at
/// publish time is still the same key material.
pub fn apply_key_set_protection(
    root: &Path,
    plan: &KeyProtectionPlan,
    current_passphrase: Option<&str>,
) -> RegistryResult<()> {
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let store = registry_snapshot(root)?;
    let entry = entry_of(&store, &plan.key_id)?;
    target_entry_unchanged(&store, &entry)?;
    let bytes = read_key_file(root, &plan.key_id)?;
    // Already under the write lock: use the locked reconcile core so a
    // previous crash's stale marker heals inside THIS transaction instead
    // of refusing the repair (the heal touches only the marker — `bytes`
    // above stays the file's authoritative form).
    reconcile_protected_marker_locked(root, &entry)?;
    let identity = load_private_key(&entry, &bytes, current_passphrase)?;
    let new_bytes = match &plan.change {
        ProtectionChange::Seal { passphrase } => {
            key_file_bytes(&identity, Some(passphrase), &plan.key_id)?
        }
        ProtectionChange::Strip => key_file_bytes(&identity, None, &plan.key_id)?,
    };
    crate::identity_keystore::write_key_file(root, &plan.key_id, &new_bytes)?;
    let mut markers = crate::identity_keystore::read_protected_markers(root)?;
    match plan.change {
        ProtectionChange::Seal { .. } => {
            markers.insert(plan.key_id.clone(), true);
        }
        ProtectionChange::Strip => {
            markers.remove(&plan.key_id);
        }
    }
    crate::identity_keystore::write_store_with_markers(root, &store, &markers)?;
    Ok(())
}

// ─── reset rework (裁决②: reset the DEFAULT key; refuse while bound) ──────────

/// Which identity a reset targets.
#[derive(Debug)]
pub enum ResetPlanTarget {
    /// Empty registry: the historical pem regeneration.
    LegacyPem,
    /// The registry default key — the B2-b semantics.
    DefaultKey { entry: IdentityKeyEntry },
}

#[derive(Debug)]
pub struct ResetPlan {
    pub target: ResetPlanTarget,
    /// SSH fingerprint of the key being destroyed ("unknown" when the legacy
    /// pem cannot be read).
    pub current_fingerprint: String,
}

pub fn plan_reset_identity(root: &Path, pem_path: &Path) -> RegistryResult<ResetPlan> {
    ensure_migrated(root, pem_path)?;
    let store = registry_snapshot(root)?;
    match resolve_implicit_target(&store)? {
        TargetKey::LegacyPem => {
            let current_fingerprint = load_or_generate(pem_path)
                .map(|id| id.ssh_fingerprint())
                .unwrap_or_else(|_| "unknown".to_string());
            Ok(ResetPlan {
                target: ResetPlanTarget::LegacyPem,
                current_fingerprint,
            })
        }
        TargetKey::Registered(entry) => {
            refuse_if_bound(&store, &entry.key_id)?;
            Ok(ResetPlan {
                current_fingerprint: display_fingerprint(&entry),
                target: ResetPlanTarget::DefaultKey { entry },
            })
        }
    }
}

// codex r5：finalize_key_retirement 与独立的 identity_retire_todo 文件随
// 「待办入注册表」一起退役——旧 key 的延后清理现在记账进注册表
// （identity_key_retire_todo，绑定旧文件实例），提交后由
// commit_registry_locked 的公共钩子按全套确认与实例比对消费；unlink
// 失败时条目本就在表中（补做幂等重试），不再有文件形态的待办。

/// Replace the registry's default key with `replacement` (registered fresh,
/// unprotected): the shared transaction of reset and the legacy
/// import-replace. The caller holds the write lock and re-validated the
/// world. Preserves the registry shape (explicit default stays explicit, the
/// lone implicit state stays implicit) and re-versions every follower (the
/// effective identity moved). Returns (old_key_id, new_key_id).
fn replace_default_key(
    root: &Path,
    pem_path: &Path,
    store: &mut RegistryStore,
    old: &IdentityKeyEntry,
    replacement: &Identity,
    slots: &UnlockSlots,
) -> RegistryResult<(String, String)> {
    let was_explicit = store.default_key_id.is_some();
    // codex r3-m P2: the retirement evidence cannot drift from the commit —
    // codex r4/r5 P2：证据与旧 key 的延后清理随注册表同一次原子写提交
    // （arm 只改内存 ops/todo；待办记下旧文件的实例身份）。
    let mut retired_ops = crate::identity_keystore::read_pem_retired_ops(root)?;
    crate::identity_keystore::arm_pem_retirement(&mut retired_ops, pem_path, &old.key_id, "replace");
    let mut retire_todo = crate::identity_keystore::read_key_retire_todo(root)?;
    // codex r6 P2：实例读取失败在替换提交前 Err，旧钥与新钥都不动。
    crate::identity_keystore::arm_key_retire_todo(&mut retire_todo, root, &old.key_id, "replace")?;
    let (new_key_id, _key_dir_unconfirmed) = register_key_in_store(root, store, replacement, None, "")?;
    if was_explicit {
        registry::set_default_key(store, &new_key_id)?;
    }
    registry::remove_entry(store, &old.key_id)?;
    if !was_explicit {
        // Lone implicit state: the effective identity moved (old lone default
        // → new lone key) — re-version every follower explicitly.
        registry::bump_default_version(store);
    }
    registry::validate_invariants(store)?;
    let mut markers = crate::identity_keystore::read_protected_markers(root)?;
    markers.remove(&old.key_id); // the destroyed key's marker dies with it
    // codex r5 6(a)：旧 key 清理统一走表待办 + 公共钩子——提交后钩子按
    // 全套确认（含新 key 所在目录的同步）与实例比对消费；确认不明就留在
    // 表待办里（新 key 目录同步未确认的形态自动涵盖）。
    crate::identity_keystore::commit_registry_locked(
        root,
        store,
        &markers,
        &retired_ops,
        &retire_todo,
    )?;
    slots.evict(&old.key_id);
    Ok((old.key_id.clone(), new_key_id))
}

/// Apply an approved reset. The registry arm destroys the default key and
/// replaces it with a fresh UNPROTECTED key (there is no passphrase prompt
/// in this flow; `identity_key_set_protection` seals it afterwards if
/// wanted); the legacy arm keeps the historical pem regeneration.
pub fn apply_reset_identity(
    root: &Path,
    pem_path: &Path,
    plan: &ResetPlan,
    slots: &UnlockSlots,
) -> RegistryResult<Identity> {
    match &plan.target {
        ResetPlanTarget::LegacyPem => regenerate(pem_path).map_err(|e| e.to_string()),
        ResetPlanTarget::DefaultKey { entry } => {
            let _guard = crate::identity_keystore::identity_store_write_lock();
            let mut store = registry_snapshot(root)?;
            // P1-1: the world the approval described — same key, still the
            // effective default, still unbound.
            target_entry_unchanged(&store, entry)?;
            refuse_if_bound(&store, &entry.key_id)?;
            let still_default = matches!(
                resolve_implicit_target(&store)?,
                TargetKey::Registered(e) if e.key_id == entry.key_id
            );
            if !still_default {
                return Err(stale_refusal());
            }
            let fresh = Identity::generate_for(IdentitySignatureAlgorithm::EcdsaP384Sha384);
            replace_default_key(root, pem_path, &mut store, entry, &fresh, slots)?;
            Ok(fresh)
        }
    }
}

// ─── export / import extensions (contract b2b §3) ─────────────────────────────

/// The `export_identity_private_jwk` plan: WHICH key, and its fingerprint
/// for the dialog copy. A locked container refuses `passphrase_required`
/// BEFORE the dialog — an approval must never be strandable behind a
/// missing unlock. NOTE: the LOCAL protection passphrase and any omta-side
/// BACKUP envelope passphrase are independent semantics (issue #5 移动端节);
/// this command returns the raw JWK, unsealed.
pub fn plan_export(
    root: &Path,
    pem_path: &Path,
    key_id: Option<&str>,
    slots: &UnlockSlots,
) -> RegistryResult<(TargetKey, String)> {
    let store = registry_snapshot(root)?;
    let target = match key_id {
        Some(id) => TargetKey::Registered(entry_of(&store, id)?),
        None => resolve_implicit_target(&store)?,
    };
    let fingerprint = match &target {
        TargetKey::Registered(entry) => entry_fingerprint(entry)?,
        TargetKey::LegacyPem => load_or_generate(pem_path)
            .map(|id| id.ssh_fingerprint())
            .unwrap_or_else(|_| "unknown".to_string()),
    };
    if let TargetKey::Registered(entry) = &target {
        if key_file_is_container(&crate::identity_keystore::key_file_path(
            root,
            &entry.key_id,
        )) && !slots.is_unlocked(&entry.key_id)
        {
            return Err(crate::error::PASSPHRASE_REQUIRED.to_string());
        }
    }
    Ok((target, fingerprint))
}

/// The export apply: re-resolve, pin the keyId whose fingerprint the
/// approval showed (drift → `identity_binding_changed`), load the private
/// key (a lock that expired while the dialog was open re-refuses
/// `passphrase_required`).
pub fn load_export_target(
    root: &Path,
    pem_path: &Path,
    key_id: Option<&str>,
    planned: &TargetKey,
    slots: &UnlockSlots,
) -> RegistryResult<Identity> {
    let store = registry_snapshot(root)?;
    let target = match key_id {
        Some(id) => TargetKey::Registered(entry_of(&store, id)?),
        None => resolve_implicit_target(&store)?,
    };
    if target_key_id(&target) != target_key_id(planned) {
        return Err(stale_refusal());
    }
    load_target(root, pem_path, &target, slots)
}

/// The legacy "replace the global identity" import semantics (B2-b step 6):
/// in the registry world this REPLACES THE DEFAULT KEY (with reset's
/// bound-refusal, 裁决② — the same class of destruction); the empty-registry
/// world keeps the historical pem replacement.
#[derive(Debug, PartialEq, Eq)]
pub enum ImportReplaceOutcome {
    /// The pem was replaced; the registry stays empty (pre-migration state).
    LegacyPem,
    /// The registry default key was replaced.
    ReplacedDefault {
        old_key_id: String,
        new_key_id: String,
    },
}

/// What the import-replace approval was given AGAINST (codex P1-2): the
/// caller captures the current default (or the legacy-pem world) BEFORE the
/// confirmation dialog; the apply validates under the §2 lock that the
/// world still matches, so a default switched in another window mid-dialog
/// can never make the import destroy a key the approval never named.
///
/// Both arms pin CONTENT IDENTITY, not just shape (codex 复审 P1-2/P2):
/// - the legacy arm records the pem's fingerprint (`None` = no pem file at
///   capture — fresh install); a pem generated or swapped mid-dialog is a
///   world the approval never named and the apply refuses;
/// - the registry arm records (keyId, default_version); the version closes
///   the X→Y→X round-trip — same keyId back in place is still a moved
///   default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportExpectation {
    LegacyPem {
        pem_fp: Option<String>,
    },
    DefaultKey {
        key_id: String,
        default_version: u64,
    },
}

/// The legacy pem's fingerprint, or `None` when no pem file exists. An
/// existing-but-unreadable pem is a hard `key_file_invalid` — the
/// expectation must name a real key or nothing, never "whatever is there".
fn legacy_pem_fingerprint(pem_path: &Path) -> RegistryResult<Option<String>> {
    if !pem_path.exists() {
        return Ok(None);
    }
    let pem = std::fs::read_to_string(pem_path)
        .map_err(|e| format!("key_file_invalid: cannot read legacy pem: {e}"))?;
    let identity = Identity::from_pkcs8_pem(&pem)
        .map_err(|e| format!("key_file_invalid: legacy pem unreadable: {e}"))?;
    Ok(Some(identity.fingerprint()))
}

impl ImportExpectation {
    /// Snapshot the current replace-target. Reading the registry NEVER
    /// triggers migration (a fresh install's boot hook owns that); an
    /// unreadable registry is a hard error, not a silent LegacyPem.
    pub fn current(root: &Path, pem_path: &Path) -> RegistryResult<Self> {
        if !crate::identity_keystore::registry_path(root).exists() {
            return Ok(ImportExpectation::LegacyPem {
                pem_fp: legacy_pem_fingerprint(pem_path)?,
            });
        }
        let store = registry_snapshot(root)?;
        match resolve_implicit_target(&store)? {
            TargetKey::LegacyPem => Ok(ImportExpectation::LegacyPem {
                pem_fp: legacy_pem_fingerprint(pem_path)?,
            }),
            TargetKey::Registered(entry) => Ok(ImportExpectation::DefaultKey {
                key_id: entry.key_id,
                default_version: store.default_version,
            }),
        }
    }

    /// The confirm-payload token form (object; `{"pem": fp|null}` for the
    /// legacy-pem world, `{"key": keyId, "v": defaultVersion}` for the
    /// registry default) so the legacy resolver path can carry the same
    /// expectation through the dialog machinery.
    pub fn to_token(&self) -> serde_json::Value {
        match self {
            ImportExpectation::LegacyPem { pem_fp } => serde_json::json!({ "pem": pem_fp }),
            ImportExpectation::DefaultKey {
                key_id,
                default_version,
            } => {
                serde_json::json!({ "key": key_id, "v": default_version })
            }
        }
    }

    pub fn from_token(value: &serde_json::Value) -> RegistryResult<Self> {
        let bad_shape =
            || format!("key_file_invalid: import expectation token has unknown shape {value}");
        let obj = value.as_object().ok_or_else(bad_shape)?;
        // Field-count strict (codex 复审 P3): the token is native-generated,
        // but anything reaching the apply must match the declared shape
        // exactly — no extra fields ride along.
        match (obj.len(), obj.get("pem"), obj.get("key"), obj.get("v")) {
            (1, Some(pem), None, None) => {
                let pem_fp = match pem {
                    serde_json::Value::Null => None,
                    serde_json::Value::String(s) => Some(s.clone()),
                    _ => return Err(bad_shape()),
                };
                Ok(ImportExpectation::LegacyPem { pem_fp })
            }
            (2, None, Some(key), Some(v)) => Ok(ImportExpectation::DefaultKey {
                key_id: key.as_str().ok_or_else(bad_shape)?.to_string(),
                default_version: v.as_u64().ok_or_else(bad_shape)?,
            }),
            _ => Err(bad_shape()),
        }
    }
}

pub fn apply_import_replace(
    root: &Path,
    pem_path: &Path,
    new_identity: &Identity,
    slots: &UnlockSlots,
    expected: &ImportExpectation,
) -> RegistryResult<ImportReplaceOutcome> {
    ensure_migrated(root, pem_path)?;
    let _guard = crate::identity_keystore::identity_store_write_lock();
    let mut store = registry_snapshot(root)?;
    // §2 old-state validation under the lock: the replace-target must be
    // exactly what the caller captured pre-dialog (codex P1-2). The old
    // same-snapshot re-read was a tautology — it could never fail.
    match (resolve_implicit_target(&store)?, expected) {
        (TargetKey::LegacyPem, ImportExpectation::LegacyPem { pem_fp }) => {
            // codex 复审 P1-2: pin the pem's CONTENT. The capture's
            // fingerprint (None = no pem at capture) must equal the pem's
            // state NOW — a key first-generated or swapped mid-dialog is
            // not the world the approval named and survives untouched.
            if legacy_pem_fingerprint(pem_path)? != *pem_fp {
                return Err(stale_refusal());
            }
            write_identity(pem_path, new_identity).map_err(|e| e.to_string())?;
            Ok(ImportReplaceOutcome::LegacyPem)
        }
        (
            TargetKey::Registered(old),
            ImportExpectation::DefaultKey {
                key_id: expected_id,
                default_version: expected_version,
            },
        ) => {
            // codex 复审 P2: the version closes the X→Y→X round-trip — the
            // keyId alone would call a moved-and-moved-back default
            // "unchanged" even though default_version moved twice.
            if &old.key_id != expected_id || store.default_version != *expected_version {
                return Err(stale_refusal());
            }
            refuse_if_bound(&store, &old.key_id)?;
            let (old_key_id, new_key_id) =
                replace_default_key(root, pem_path, &mut store, &old, new_identity, slots)?;
            Ok(ImportReplaceOutcome::ReplacedDefault {
                old_key_id,
                new_key_id,
            })
        }
        (TargetKey::Registered(_), ImportExpectation::LegacyPem { .. })
        | (TargetKey::LegacyPem, ImportExpectation::DefaultKey { .. }) => Err(stale_refusal()),
    }
}

// ─── per-key comments + registry-default public data (contract b2b §5) ────────

/// The per-key authorized_keys comment storage key (B2-b step 6, contract
/// b2b §5: comments live per keyId). An EMPTY keyId addresses the legacy
/// single-key store key (the pre-B2-b shape, still the legacy pem target's
/// key).
pub fn identity_comment_storage_key(key_id: &str) -> String {
    if key_id.is_empty() {
        "identity_comment".to_string()
    } else {
        format!("identity_comment:{key_id}")
    }
}

/// Read-side migration compat: a key with no per-key comment falls back to
/// the legacy single-key comment — the migrated key keeps the comment the
/// user set pre-B2-b, and the legacy surfaces keep showing it.
pub fn resolve_identity_comment(per_key: Option<String>, legacy: Option<String>) -> Option<String> {
    let non_blank = |value: Option<String>| value.filter(|s| !s.trim().is_empty());
    non_blank(per_key).or_else(|| non_blank(legacy))
}

/// Standard Base64 of the raw public key — the `identity_get_pubkey` shape,
/// computed from the registry's PUBLIC data (no private key load, no unlock:
/// a locked container still answers its public half).
pub fn entry_public_key_b64(entry: &IdentityKeyEntry) -> RegistryResult<String> {
    use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
    Ok(BASE64.encode(entry_pubkey_raw(entry)?))
}

/// The legacy-format fingerprint (lowercase hex sha256 of the raw public
/// key) — the `identity_fingerprint` shape, from the registry's public data.
pub fn entry_fingerprint_hex(entry: &IdentityKeyEntry) -> RegistryResult<String> {
    Ok(omt_common::crypto::hex_lower(&Sha256::digest(entry_pubkey_raw(entry)?)))
}

// Resolve through the same binding guard as signing. Only an empty registry
// permits callers to read the legacy PEM.
fn default_public_entry(root: &Path) -> RegistryResult<Option<IdentityKeyEntry>> {
    match resolve_target_with(&registry_snapshot(root)?, None)? {
        TargetKey::LegacyPem => Ok(None),
        TargetKey::Registered(entry) => Ok(Some(entry)),
    }
}

pub fn registry_default_fingerprint(root: &Path) -> RegistryResult<Option<String>> {
    default_public_entry(root)?.as_ref().map(entry_fingerprint_hex).transpose()
}

pub fn registry_default_public_key_b64(root: &Path) -> RegistryResult<Option<String>> {
    default_public_entry(root)?.as_ref().map(entry_public_key_b64).transpose()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, VerifyingKey};
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    /// codex r3-m 顺手项：旧 PEM 的写入走 `write_private_atomic`（数据
    /// fsync + rename 后目录 sync；rename 之后的持久化失败只警告、不把
    /// 已生效的写入报成失败）。旧的 write_private_file 两者皆无，已删除。
    #[test]
    fn the_legacy_pem_write_goes_through_the_atomic_private_writer() {
        let src = include_str!("identity.rs");
        let body = src
            .split("pub fn write_identity(")
            .nth(1)
            .expect("write_identity present")
            .split("\npub fn ")
            .next()
            .expect("write_identity body")
            .to_string();
        assert!(
            body.contains("write_private_atomic("),
            "write_identity must use the shared atomic private writer (data fsync + \
             directory sync):\n{body}"
        );
        assert!(
            // 拼接避开自匹配：源文件里含测试自己的断言文本
            !src.contains(&format!("fn write_private_file{}", "(path: &Path")),
            "the fsync-less private writer must be gone"
        );
    }

    // 1. generate → to_pem → from_pem → sign + verify still works.
    #[test]
    fn generate_roundtrip() {
        let id = Identity::generate();
        let pem = id.to_pkcs8_pem().expect("to_pkcs8_pem");
        let id2 = Identity::from_pkcs8_pem(&pem).expect("from_pkcs8_pem");

        let msg = b"roundtrip test message";
        let sig_bytes = id2.sign(msg);
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        let vk = VerifyingKey::from_bytes(id2.public_key_bytes().as_slice().try_into().unwrap())
            .expect("verifying key");
        vk.verify_strict(msg, &sig)
            .expect("signature should verify");
    }

    // 2. fingerprint() == lowercase hex of sha256(pubkey_bytes).
    #[test]
    fn fingerprint_matches_pubkey_sha256() {
        let id = Identity::generate();
        let expected = omt_common::crypto::hex_lower(&Sha256::digest(id.public_key_bytes()));
        assert_eq!(id.fingerprint(), expected);
    }

    #[test]
    fn ssh_fingerprint_matches_ssh_keygen_for_rfc8032_key() {
        let id = Identity::from_webcrypto_jwk(&serde_json::json!({
            "kty": "OKP", "crv": "Ed25519",
            "d": "nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A",
            "x": "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo",
        }))
        .unwrap();
        // Produced by ssh-keygen -lf for the public key in RFC 8032 test 1.
        assert_eq!(
            id.ssh_fingerprint(),
            "SHA256:bbXpuKG6zhzdmnxq256TlqzFBzRl2f6OOg722cYNbU8"
        );
    }

    // 3. sign + verify with VerifyingKey::verify_strict.
    #[test]
    fn sign_verify() {
        let id = Identity::generate();
        let msg = b"hello omtn-android";
        let sig_bytes = id.sign(msg);
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        let vk = VerifyingKey::from_bytes(id.public_key_bytes().as_slice().try_into().unwrap())
            .expect("verifying key");
        vk.verify_strict(msg, &sig)
            .expect("verify_strict should pass");
    }

    // 4. load_or_generate creates new file, subsequent call returns same identity.
    #[test]
    fn load_or_generate_creates_new() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.pem");

        let id1 = load_or_generate(&path).expect("first call");
        assert!(path.exists(), "PEM file should exist after first call");

        // Verify PEM content is parseable.
        let pem = std::fs::read_to_string(&path).unwrap();
        Identity::from_pkcs8_pem(&pem).expect("file contains valid PEM");

        // Second call loads the same key.
        let id2 = load_or_generate(&path).expect("second call");
        assert_eq!(
            id1.fingerprint(),
            id2.fingerprint(),
            "fingerprints should match on reload"
        );
    }

    // 5. load_or_generate rejects malformed file — does NOT silently overwrite.
    #[test]
    fn load_or_generate_rejects_malformed() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.pem");
        std::fs::write(&path, b"garbage not a PEM").unwrap();

        let result = load_or_generate(&path);
        assert!(
            result.is_err(),
            "should return Err for malformed identity file"
        );
    }

    #[test]
    fn regenerate_replaces_existing_identity() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.pem");
        let old = load_or_generate(&path).expect("initial identity");

        let new = regenerate(&path).expect("replacement identity");
        let loaded = load_or_generate(&path).expect("load replacement");

        assert_ne!(old.fingerprint(), new.fingerprint());
        assert_eq!(new.fingerprint(), loaded.fingerprint());
    }

    // 6. from_pkcs8_pem rejects an RSA key PEM.
    #[test]
    fn from_pkcs8_pem_rejects_rsa() {
        // Minimal RSA PKCS#8 private key PEM (2048-bit, DER-encoded header only —
        // enough to have the right PEM label but wrong OID for Ed25519).
        let rsa_pem = "-----BEGIN PRIVATE KEY-----\n\
            MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7o4qne60TB3wo\n\
            pTSFBKUBsGfHp1cDRFcTM0OlvbNP41vMfQD5TzW+R7JAq+AAoXXr9xhY/5BQWDPE\n\
            -----END PRIVATE KEY-----\n";

        let result = Identity::from_pkcs8_pem(rsa_pem);
        assert!(
            result.is_err(),
            "RSA key PEM should be rejected by from_pkcs8_pem"
        );
    }

    // 7. RFC 8032 Test 1 vector pins the JWK encoding: d = seed, x = public key,
    //    unpadded base64url (what WebCrypto exportKey('jwk') produces).
    #[test]
    fn to_webcrypto_jwk_rfc8032_vector() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64URL, Engine as _};

        fn decode_hex(s: &str) -> [u8; 32] {
            let mut out = [0u8; 32];
            for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
                let hex = std::str::from_utf8(chunk).unwrap();
                out[i] = u8::from_str_radix(hex, 16).unwrap();
            }
            out
        }

        let seed = decode_hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let public = decode_hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        let signing_key = SigningKey::from_bytes(&seed);
        let id = Identity::from_signing_key(IdentitySigningKey::Ed25519(signing_key));

        let jwk = id.to_webcrypto_jwk();
        assert_eq!(jwk["kty"], "OKP");
        assert_eq!(jwk["crv"], "Ed25519");
        assert_eq!(jwk["d"].as_str().unwrap(), B64URL.encode(seed));
        assert_eq!(jwk["x"].as_str().unwrap(), B64URL.encode(public));
        for field in ["d", "x"] {
            let value = jwk[field].as_str().unwrap();
            assert!(
                !value.contains('='),
                "JWK {field} must be unpadded base64url"
            );
            assert!(
                !value.contains('+') && !value.contains('/'),
                "JWK {field} must use the URL-safe alphabet"
            );
        }
    }

    // 8. Generated keys: x decodes back to public_key_bytes; d decodes to 32 bytes.
    #[test]
    fn to_webcrypto_jwk_matches_public_key_bytes() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64URL, Engine as _};

        let id = Identity::generate();
        let jwk = id.to_webcrypto_jwk();
        let x = B64URL.decode(jwk["x"].as_str().unwrap()).unwrap();
        assert_eq!(x, id.public_key_bytes().to_vec());
        let d = B64URL.decode(jwk["d"].as_str().unwrap()).unwrap();
        assert_eq!(d.len(), 32);
    }

    // ─── B2-b step 3: registry-backed resolution ────────────────────────────

    use crate::identity_keystore as ks;

    const SCOPE: &str = "AAAAAAAAAAAAAAAAAAAAAA"; // 22-char base64url (16 bytes)

    fn setup_root() -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let pem = dir.path().join("identity.pem");
        (dir, pem)
    }

    /// Fresh per-test unlock slots — the process-global slots would leak
    /// state across the parallel test threads.
    fn fresh_slots() -> UnlockSlots {
        UnlockSlots::default()
    }

    /// Write `identity`'s pem as `path` (0600 not needed for tests).
    fn plant_pem(path: &Path, identity: &Identity) {
        std::fs::write(path, identity.to_pkcs8_pem().unwrap().as_bytes()).unwrap();
    }

    /// Register a SECOND key into an already-migrated root and make it the
    /// explicit default (two keys force one). Returns its keyId.
    fn register_second_key(root: &Path, id: &Identity) -> String {
        let key_id = ks::key_id_of(id);
        std::fs::write(
            ks::key_file_path(root, &key_id),
            id.to_pkcs8_pem().unwrap().as_bytes(),
        )
        .unwrap();
        let mut store = ks::read_store(root).unwrap();
        registry::register_entry(
            &mut store,
            IdentityKeyEntry {
                key_id: key_id.clone(),
                path: None,
                pubkey_ssh: ks::pubkey_ssh_line(id),
                comment: "second".to_string(),
                created_at: 1,
            },
        )
        .unwrap();
        registry::set_default_key(&mut store, &key_id).unwrap();
        let _guard = ks::identity_store_write_lock();
        ks::write_store(root, &store).unwrap();
        key_id
    }

    fn keyref(scope: &str, device: &str, key_id: Option<&str>, version: u64) -> KeyRefParams {
        KeyRefParams {
            global: false,
            scope: Some(scope.to_string()),
            device_id: Some(device.to_string()),
            key_id: key_id.map(str::to_string),
            binding_version: Some(version),
        }
    }

    #[test]
    fn keyref_params_deserialize_camel_case() {
        let kr: KeyRefParams = serde_json::from_value(serde_json::json!({
            "scope": SCOPE,
            "deviceId": "dev-1",
            "keyId": "abc",
            "bindingVersion": 3,
            "global": false,
        }))
        .unwrap();
        assert_eq!(kr.scope.as_deref(), Some(SCOPE));
        assert_eq!(kr.device_id.as_deref(), Some("dev-1"));
        assert_eq!(kr.key_id.as_deref(), Some("abc"));
        assert_eq!(kr.binding_version, Some(3));
        assert!(!kr.global);
        // Absent fields default — an old page sends no keyRef at all, a new
        // one may send `{global:true}` only.
        let bare: KeyRefParams =
            serde_json::from_value(serde_json::json!({"global": true})).unwrap();
        assert!(bare.global);
        assert!(bare.scope.is_none() && bare.binding_version.is_none());
    }

    #[test]
    fn keyref_blank_scope_or_device_is_rejected() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let store = ks::read_store(dir.path()).unwrap();

        for kr in [
            KeyRefParams {
                global: false,
                scope: None,
                device_id: Some("dev".into()),
                key_id: None,
                binding_version: None,
            },
            keyref("", "dev", None, 0),
            keyref("  ", "dev", None, 0),
        ] {
            let err = resolve_target_with(&store, Some(&kr)).unwrap_err();
            assert_eq!(err, "invalid keyRef: scope missing", "{err}");
        }
        for kr in [
            KeyRefParams {
                global: false,
                scope: Some(SCOPE.into()),
                device_id: None,
                key_id: None,
                binding_version: None,
            },
            keyref(SCOPE, "", None, 0),
        ] {
            let err = resolve_target_with(&store, Some(&kr)).unwrap_err();
            assert_eq!(err, "invalid keyRef: deviceId missing", "{err}");
        }
    }

    #[test]
    fn keyref_stale_snapshot_is_binding_changed() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);

        // Bind k2 to (SCOPE, dev-1).
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k2_id).unwrap();
        let bound_version = registry::effective_version(&store, SCOPE, "dev-1");
        {
            let _guard = ks::identity_store_write_lock();
            ks::write_store(dir.path(), &store).unwrap();
        }
        let store = ks::read_store(dir.path()).unwrap();

        // Stale version → identity_binding_changed.
        let err = resolve_target_with(
            &store,
            Some(&keyref(
                SCOPE,
                "dev-1",
                Some(&k2_id),
                bound_version.saturating_sub(1),
            )),
        )
        .unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");

        // A keyId pinned to the OLD follower key is also stale.
        let k1_id = ks::key_id_of(&k1);
        let err = resolve_target_with(
            &store,
            Some(&keyref(SCOPE, "dev-1", Some(&k1_id), bound_version)),
        )
        .unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");

        // A matching snapshot resolves the bound key.
        let target = resolve_target_with(
            &store,
            Some(&keyref(SCOPE, "dev-1", Some(&k2_id), bound_version)),
        )
        .unwrap();
        assert!(matches!(&target, TargetKey::Registered(e) if e.key_id == k2_id));
    }

    #[test]
    fn keyref_unknown_keyid_is_key_not_found() {
        let (dir, _pem) = setup_root();
        // Empty registry: pinning any keyId while native resolves "no key"
        // means the registry moved under the snapshot — key_not_found, never
        // a silent fall-through to the legacy pem.
        let store = ks::read_store(dir.path()).unwrap();
        let err = resolve_target_with(&store, Some(&keyref(SCOPE, "dev-1", Some("ghost"), 0)))
            .unwrap_err();
        assert_eq!(err, "identity_key_not_found");
    }

    #[test]
    fn no_keyref_with_binding_is_context_required() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k1_id = ks::key_id_of(&k1);
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k1_id).unwrap();
        {
            let _guard = ks::identity_store_write_lock();
            ks::write_store(dir.path(), &store).unwrap();
        }

        let err = resolve_target(dir.path(), None).unwrap_err();
        assert!(err.starts_with("identity_context_required"), "{err}");
        // The {global:true} sentinel is an explicit context — allowed.
        let target = resolve_target(
            dir.path(),
            Some(&KeyRefParams {
                global: true,
                ..Default::default()
            }),
        )
        .unwrap();
        assert!(matches!(&target, TargetKey::Registered(e) if e.key_id == k1_id));
    }

    #[test]
    fn no_keyref_no_binding_resolves_the_migrated_default_key() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();

        let (target, loaded) = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap();
        assert!(matches!(target, TargetKey::Registered(_)));
        // Same key as the legacy pem — migration must not rotate identity.
        assert_eq!(loaded.fingerprint(), id.fingerprint());
        assert_eq!(
            ks::pubkey_ssh_line(&loaded),
            store_pubkey_line(dir.path(), &ks::key_id_of(&id))
        );
    }

    #[test]
    fn empty_registry_falls_back_to_the_legacy_pem() {
        let (dir, pem) = setup_root();
        // Fresh install: no pem, no registry — the legacy path generates.
        let (target, id) = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap();
        assert!(matches!(target, TargetKey::LegacyPem));
        assert!(pem.exists());
        // An existing pem loads unchanged.
        let again = resolve_and_load(dir.path(), &pem, None, &fresh_slots())
            .unwrap()
            .1;
        assert_eq!(again.fingerprint(), id.fingerprint());
        // A keyRef over an empty registry with NO pinned keyId validates at
        // version 0 and still resolves the legacy target.
        let (target, _) = resolve_and_load(
            dir.path(),
            &pem,
            Some(&keyref(SCOPE, "dev-1", None, 0)),
            &fresh_slots(),
        )
        .unwrap();
        assert!(matches!(target, TargetKey::LegacyPem));
    }

    #[test]
    fn keyref_signs_with_the_bound_key() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);

        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-2", &k2_id).unwrap();
        let version = registry::effective_version(&store, SCOPE, "dev-2");
        {
            let _guard = ks::identity_store_write_lock();
            ks::write_store(dir.path(), &store).unwrap();
        }

        let (target, signer) = resolve_and_load(
            dir.path(),
            &pem,
            Some(&keyref(SCOPE, "dev-2", Some(&k2_id), version)),
            &fresh_slots(),
        )
        .unwrap();
        assert!(matches!(&target, TargetKey::Registered(e) if e.key_id == k2_id));

        // The signature verifies under k2's public key and NOT under k1's.
        use ed25519_dalek::{Signature, VerifyingKey};
        let msg = b"device-scoped payload";
        let sig = Signature::from_slice(&signer.sign(msg)).unwrap();
        let vk2 =
            VerifyingKey::from_bytes(k2.public_key_bytes().as_slice().try_into().unwrap()).unwrap();
        let vk1 =
            VerifyingKey::from_bytes(k1.public_key_bytes().as_slice().try_into().unwrap()).unwrap();
        vk2.verify_strict(msg, &sig)
            .expect("bound key signature verifies");
        assert!(vk1.verify_strict(msg, &sig).is_err());
    }

    #[test]
    fn container_key_file_reports_passphrase_required() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = ks::key_id_of(&id);
        // A REAL sealed container registered as protected: before any unlock
        // the stable code tells omta a passphrase is due (contract b2b §1.3
        // third row). The load path never opens the container — but since
        // the codex P2 fix it DOES structurally validate it first, so the
        // fixture must be a structurally valid container (a stub body would
        // now correctly fail as key_file_invalid before prompting).
        seal_key_as_container(dir.path(), &id, "any-pass");
        mark_protected(dir.path(), &key_id);

        let err = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap_err();
        assert_eq!(err, "passphrase_required");
    }

    /// Register `key_id` as a protected (container-form) key in the mobile
    /// marker map — the write half of what step 6's generate/set_protection
    /// will do for real.
    fn mark_protected(root: &Path, key_id: &str) {
        let store = ks::read_store(root).unwrap();
        let mut markers = ks::read_protected_markers(root).unwrap();
        markers.insert(key_id.to_string(), true);
        let _guard = ks::identity_store_write_lock();
        ks::write_store_with_markers(root, &store, &markers).unwrap();
    }

    #[test]
    fn missing_registered_key_file_is_key_file_unavailable() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        std::fs::remove_file(ks::key_file_path(dir.path(), &ks::key_id_of(&id))).unwrap();

        let err = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap_err();
        assert!(err.starts_with("key_file_unavailable"), "{err}");
    }

    #[test]
    fn swapped_registered_key_file_is_identity_key_changed() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        // k1's slot now holds k2's pem — never sign with the swapped file.
        let k2 = Identity::generate();
        plant_pem(&ks::key_file_path(dir.path(), &ks::key_id_of(&k1)), &k2);

        let err = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap_err();
        assert!(err.starts_with("identity_key_changed"), "{err}");
    }

    #[test]
    fn registry_view_shape_after_migration() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();

        let view = registry_view(dir.path(), &fresh_slots()).unwrap();
        assert_eq!(view.keys.len(), 1);
        let key = &view.keys[0];
        assert_eq!(key.key_id, ks::key_id_of(&id));
        assert_eq!(key.pubkey_ssh, ks::pubkey_ssh_line(&id));
        assert_eq!(key.comment, "migrated");
        assert!(key.created_at > 0);
        assert_eq!(key.source, "explicit");
        assert!(!key.encrypted);
        assert!(!key.unlocked); // constant until step 5
        assert_eq!(view.default_key_id, None); // single-key compat state
        assert!(view.bindings.is_empty());
        assert_eq!(view.default_version, 0);
        assert!(view.device_versions.is_empty());
    }

    #[test]
    fn registry_view_marks_containers_and_reports_bindings() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        std::fs::write(ks::key_file_path(dir.path(), &k2_id), b"OMTK\x01").unwrap();
        mark_protected(dir.path(), &k2_id);

        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-9", &k2_id).unwrap();
        let bound_version = registry::effective_version(&store, SCOPE, "dev-9");
        {
            let _guard = ks::identity_store_write_lock();
            ks::write_store(dir.path(), &store).unwrap();
        }

        let view = registry_view(dir.path(), &fresh_slots()).unwrap();
        // default_version bumped by set_default_key during setup.
        assert!(view.default_version >= 1);
        assert_eq!(view.default_key_id.as_deref(), Some(k2_id.as_str()));
        assert_eq!(view.keys.len(), 2);
        let by_encrypted: Vec<bool> = {
            let mut v: Vec<bool> = view.keys.iter().map(|k| k.encrypted).collect();
            v.sort();
            v
        };
        assert_eq!(by_encrypted, vec![false, true], "one container, one PEM");
        let binding = &view.bindings[SCOPE]["dev-9"];
        assert_eq!(binding["keyId"].as_str().unwrap(), k2_id);
        assert_eq!(binding["bindingVersion"].as_u64().unwrap(), bound_version);
        assert_eq!(
            view.device_versions[SCOPE]["dev-9"].as_u64().unwrap(),
            bound_version
        );
    }

    /// The registered pubkey line as the store holds it.
    fn store_pubkey_line(root: &Path, key_id: &str) -> String {
        ks::read_store(root)
            .unwrap()
            .keys
            .iter()
            .find(|k| k.key_id == key_id)
            .map(|k| k.pubkey_ssh.clone())
            .unwrap()
    }

    // ─── B2-b step 4: binding mutations ────────────────────────────────────

    /// Locked store write — tests playing the concurrent-writer role use the
    /// same write discipline the applies do.
    fn write_store_locked(root: &Path, store: &RegistryStore) {
        let _guard = ks::identity_store_write_lock();
        ks::write_store(root, store).unwrap();
    }

    /// A migrated two-key root: k1 migrated from the pem, k2 registered as
    /// the explicit default (default_version = 1). Returns (k1_id, k2_id).
    fn two_key_root(dir: &TempDir, pem: &Path, k1: &Identity, k2: &Identity) -> (String, String) {
        plant_pem(pem, k1);
        ks::migrate_legacy_identity_pem(dir.path(), pem).unwrap();
        let k2_id = register_second_key(dir.path(), k2);
        (ks::key_id_of(k1), k2_id)
    }

    #[test]
    fn binding_set_plan_validates_scope_device_and_keyid() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, _k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        // Shape errors BEFORE any dialog (task C: shared validators).
        assert_eq!(
            plan_binding_set(&store, "short", "dev-1", &k1_id).unwrap_err(),
            "invalid scope"
        );
        assert_eq!(
            plan_binding_set(&store, SCOPE, "bad id!", &k1_id).unwrap_err(),
            "invalid deviceId"
        );
        // An unregistered keyId is a stable refusal, never a dialog.
        assert_eq!(
            plan_binding_set(&store, SCOPE, "dev-1", "ghost").unwrap_err(),
            "identity_key_not_found"
        );
        assert!(plan_binding_set(&store, SCOPE, "dev-1", &k1_id).is_ok());
    }

    #[test]
    fn binding_set_applies_version_and_invalidates_old_snapshots() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        // First bind: the plan shows the key the device FOLLOWS as current.
        let follow_version = registry::effective_version(&store, SCOPE, "dev-1");
        let plan = plan_binding_set(&store, SCOPE, "dev-1", &k1_id).unwrap();
        assert_eq!(plan.old_binding, None);
        assert_eq!(plan.old_effective.key_id.as_deref(), Some(k2_id.as_str()));
        assert_eq!(plan.old_effective.version, follow_version);
        assert!(plan.current.as_ref().is_some_and(|e| e.key_id == k2_id));

        // Monotonic +1 over everything the device has observed.
        let version = apply_binding_set(dir.path(), &plan).unwrap();
        assert_eq!(version, follow_version + 1);

        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(
            registry::effective_binding(&after, SCOPE, "dev-1"),
            (Some(k1_id.clone()), version)
        );
        // The OLD follower snapshot is stale in both pinned and version-only
        // form — the invalidation chain (validate_snapshot is what the
        // pubkey/sign commands run).
        for pin in [Some(k2_id.as_str()), None] {
            let err = registry::validate_snapshot(&after, SCOPE, "dev-1", pin, follow_version)
                .unwrap_err();
            assert!(err.starts_with("identity_binding_changed"), "{err}");
        }
        // A fresh snapshot resolves the bound key.
        assert_eq!(
            registry::validate_snapshot(&after, SCOPE, "dev-1", Some(&k1_id), version).unwrap(),
            k1_id
        );
        // The registry view reports it (the command's return shape).
        let view = registry_view(dir.path(), &fresh_slots()).unwrap();
        assert_eq!(
            view.bindings[SCOPE]["dev-1"]["keyId"].as_str(),
            Some(k1_id.as_str())
        );
        assert_eq!(
            view.bindings[SCOPE]["dev-1"]["bindingVersion"].as_u64(),
            Some(version)
        );
    }

    /// P1-1: between the read the dialog was built from and the approval,
    /// another writer bound the device — the apply must refuse and leave the
    /// store byte-identical.
    #[test]
    fn binding_set_refuses_when_registry_moved_during_confirm() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        let plan = plan_binding_set(&store, SCOPE, "dev-1", &k2_id).unwrap();
        // "User thinks" — a concurrent invoke binds dev-1 to k1.
        let mut moved = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut moved, SCOPE, "dev-1", &k1_id).unwrap();
        write_store_locked(dir.path(), &moved);

        let bytes = std::fs::read(ks::registry_path(dir.path())).unwrap();
        let err = apply_binding_set(dir.path(), &plan).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(
            std::fs::read(ks::registry_path(dir.path())).unwrap(),
            bytes,
            "a refused apply must write nothing"
        );
        // The concurrent writer's world is what remains.
        assert_eq!(
            registry::effective_binding(&ks::read_store(dir.path()).unwrap(), SCOPE, "dev-1")
                .0
                .as_deref(),
            Some(k1_id.as_str())
        );
    }

    /// P1-1, effective-identity arm: a default switch that happened while
    /// the dialog was open also refuses (the approval described a different
    /// effective identity).
    #[test]
    fn binding_set_refuses_when_default_moved_during_confirm() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        let plan = plan_binding_set(&store, SCOPE, "dev-1", &k2_id).unwrap();
        let mut moved = ks::read_store(dir.path()).unwrap();
        registry::set_default_key(&mut moved, &k1_id).unwrap(); // bumps default_version
        write_store_locked(dir.path(), &moved);

        let bytes = std::fs::read(ks::registry_path(dir.path())).unwrap();
        let err = apply_binding_set(dir.path(), &plan).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(std::fs::read(ks::registry_path(dir.path())).unwrap(), bytes);
    }

    #[test]
    fn binding_set_refuses_when_target_unregistered_during_confirm() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        let plan = plan_binding_set(&store, SCOPE, "dev-1", &k2_id).unwrap();
        // Concurrent: k2's default is re-pointed and k2 removed.
        let mut moved = ks::read_store(dir.path()).unwrap();
        registry::set_default_key(&mut moved, &k1_id).unwrap();
        registry::remove_entry(&mut moved, &k2_id).unwrap();
        write_store_locked(dir.path(), &moved);

        // The target guard runs first: the keyId the approval named is gone.
        let err = apply_binding_set(dir.path(), &plan).unwrap_err();
        assert_eq!(err, "identity_key_not_found");
    }

    /// A declined confirmation applies nothing: the plans are read-only and
    /// the applies are the ONLY writers — not calling apply leaves the store
    /// byte-identical (the commands' declined arm just returns an error).
    #[test]
    fn binding_plans_never_write_and_unbound_clear_is_noop() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let bytes = std::fs::read(ks::registry_path(dir.path())).unwrap();
        let store = ks::read_store(dir.path()).unwrap();
        let key_id = ks::key_id_of(&id);

        // Nothing bound: the clear plan is a no-op (no dialog, no mutation).
        assert!(plan_binding_clear(&store, SCOPE, "dev-1")
            .unwrap()
            .is_none());
        // All three plan halves are pure reads.
        plan_binding_set(&store, SCOPE, "dev-1", &key_id).unwrap();
        plan_default_key_set(&store, Some(&key_id)).unwrap();
        assert_eq!(std::fs::read(ks::registry_path(dir.path())).unwrap(), bytes);
    }

    #[test]
    fn binding_clear_removes_binding_and_versions_forward() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);

        // Bind dev-1 → k1 through the real flow.
        let store0 = ks::read_store(dir.path()).unwrap();
        let plan0 = plan_binding_set(&store0, SCOPE, "dev-1", &k1_id).unwrap();
        let bound_version = apply_binding_set(dir.path(), &plan0).unwrap();

        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_binding_clear(&store, SCOPE, "dev-1")
            .unwrap()
            .expect("bound");
        assert_eq!(plan.old_binding.key_id, k1_id);
        assert_eq!(plan.old_binding.version, bound_version);
        // The dialog names the fallback: the follower identity (default k2).
        assert!(plan.follow.as_ref().is_some_and(|e| e.key_id == k2_id));

        let cleared_version = apply_binding_clear(dir.path(), &plan).unwrap();
        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(
            registry::effective_binding(&after, SCOPE, "dev-1"),
            (Some(k2_id.clone()), cleared_version),
            "cleared device follows the default again"
        );
        // The following state it re-enters is versioned BEYOND anything it
        // observed while bound — both snapshot forms from that period fail.
        assert!(cleared_version > bound_version);
        for pin in [Some(k1_id.as_str()), None] {
            let err = registry::validate_snapshot(&after, SCOPE, "dev-1", pin, bound_version)
                .unwrap_err();
            assert!(err.starts_with("identity_binding_changed"), "{err}");
        }
        assert_eq!(
            registry::validate_snapshot(&after, SCOPE, "dev-1", Some(&k2_id), cleared_version)
                .unwrap(),
            k2_id
        );
        // Re-planning the clear is now a no-op.
        assert!(plan_binding_clear(&after, SCOPE, "dev-1")
            .unwrap()
            .is_none());
    }

    /// P1-1 for clear: the binding was replaced while the dialog was open.
    #[test]
    fn binding_clear_refuses_when_registry_moved_during_confirm() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);

        let mut bound = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut bound, SCOPE, "dev-1", &k2_id).unwrap();
        write_store_locked(dir.path(), &bound);

        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_binding_clear(&store, SCOPE, "dev-1")
            .unwrap()
            .expect("bound");
        // Concurrent: dev-1 re-bound to k1.
        let mut moved = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut moved, SCOPE, "dev-1", &k1_id).unwrap();
        write_store_locked(dir.path(), &moved);

        let bytes = std::fs::read(ks::registry_path(dir.path())).unwrap();
        let err = apply_binding_clear(dir.path(), &plan).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(std::fs::read(ks::registry_path(dir.path())).unwrap(), bytes);
    }

    #[test]
    fn default_key_set_bumps_default_and_all_device_versions() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);

        // One explicitly bound device and one pure follower (never seen).
        let mut bound = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut bound, SCOPE, "dev-b", &k2_id).unwrap();
        write_store_locked(dir.path(), &bound);
        let store = ks::read_store(dir.path()).unwrap();
        let bound_version = registry::effective_version(&store, SCOPE, "dev-b");
        let follow_version = registry::effective_version(&store, SCOPE, "dev-f");

        let plan = plan_default_key_set(&store, Some(&k1_id)).unwrap();
        assert_eq!(plan.old_default.as_deref(), Some(k2_id.as_str()));
        apply_default_key_set(dir.path(), &plan).unwrap();

        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(after.default_key_id.as_deref(), Some(k1_id.as_str()));
        assert_eq!(after.default_version, store.default_version + 1);
        // Follower version moved — old follower snapshots are stale, the
        // fresh one resolves the new default.
        let follow_after = registry::effective_version(&after, SCOPE, "dev-f");
        assert!(follow_after > follow_version);
        assert!(
            registry::validate_snapshot(&after, SCOPE, "dev-f", Some(&k2_id), follow_version)
                .unwrap_err()
                .starts_with("identity_binding_changed")
        );
        assert_eq!(
            registry::validate_snapshot(&after, SCOPE, "dev-f", Some(&k1_id), follow_after)
                .unwrap(),
            k1_id
        );
        // Explicitly bound devices are re-versioned too (bump_default_version
        // bumps every known counter + binding entry).
        let (bound_key, bound_after) = registry::effective_binding(&after, SCOPE, "dev-b");
        assert_eq!(bound_key.as_deref(), Some(k2_id.as_str()));
        assert!(bound_after > bound_version);
        assert!(
            registry::validate_snapshot(&after, SCOPE, "dev-b", Some(&k2_id), bound_version)
                .unwrap_err()
                .starts_with("identity_binding_changed")
        );
    }

    /// P1-1 for the default switch: another default change landed while the
    /// dialog was open (even to the SAME target — the version must match).
    #[test]
    fn default_key_set_refuses_when_default_moved_during_confirm() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, _k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        let plan = plan_default_key_set(&store, Some(&k1_id)).unwrap();
        let mut moved = ks::read_store(dir.path()).unwrap();
        registry::set_default_key(&mut moved, &k1_id).unwrap();
        write_store_locked(dir.path(), &moved);

        let bytes = std::fs::read(ks::registry_path(dir.path())).unwrap();
        let err = apply_default_key_set(dir.path(), &plan).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(std::fs::read(ks::registry_path(dir.path())).unwrap(), bytes);
    }

    #[test]
    fn default_key_reroot_guards() {
        // Two keys: the null re-root is refused at plan time.
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();
        let err = plan_default_key_set(&store, None).unwrap_err();
        assert!(err.contains("invariant violated"), "{err}");

        // Single key with an explicit default: the re-root applies and
        // re-versions everyone.
        let (dir2, pem2) = setup_root();
        let solo = Identity::generate();
        plant_pem(&pem2, &solo);
        ks::migrate_legacy_identity_pem(dir2.path(), &pem2).unwrap();
        let solo_id = ks::key_id_of(&solo);
        let mut store2 = ks::read_store(dir2.path()).unwrap();
        registry::set_default_key(&mut store2, &solo_id).unwrap();
        write_store_locked(dir2.path(), &store2);
        let store2 = ks::read_store(dir2.path()).unwrap();

        let plan = plan_default_key_set(&store2, None).unwrap();
        apply_default_key_set(dir2.path(), &plan).unwrap();
        let after = ks::read_store(dir2.path()).unwrap();
        assert_eq!(after.default_key_id, None);
        assert_eq!(after.default_version, store2.default_version + 1);
        assert!(
            registry::effective_version(&after, SCOPE, "dev-1")
                > registry::effective_version(&store2, SCOPE, "dev-1")
        );

        // Drift: a second key landed while the re-root dialog was open.
        let (dir3, pem3) = setup_root();
        let k3 = Identity::generate();
        plant_pem(&pem3, &k3);
        ks::migrate_legacy_identity_pem(dir3.path(), &pem3).unwrap();
        let k3_id = ks::key_id_of(&k3);
        let mut store3 = ks::read_store(dir3.path()).unwrap();
        registry::set_default_key(&mut store3, &k3_id).unwrap();
        write_store_locked(dir3.path(), &store3);
        let store3 = ks::read_store(dir3.path()).unwrap();

        let plan3 = plan_default_key_set(&store3, None).unwrap();
        let k4 = Identity::generate();
        let mut moved = ks::read_store(dir3.path()).unwrap();
        std::fs::write(
            ks::key_file_path(dir3.path(), &ks::key_id_of(&k4)),
            k4.to_pkcs8_pem().unwrap().as_bytes(),
        )
        .unwrap();
        registry::register_entry(
            &mut moved,
            IdentityKeyEntry {
                key_id: ks::key_id_of(&k4),
                path: None,
                pubkey_ssh: ks::pubkey_ssh_line(&k4),
                comment: "second".to_string(),
                created_at: 1,
            },
        )
        .unwrap();
        registry::set_default_key(&mut moved, &ks::key_id_of(&k4)).unwrap();
        write_store_locked(dir3.path(), &moved);

        let bytes = std::fs::read(ks::registry_path(dir3.path())).unwrap();
        let err = apply_default_key_set(dir3.path(), &plan3).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(
            std::fs::read(ks::registry_path(dir3.path())).unwrap(),
            bytes
        );
    }

    /// The dialog bodies carry the desktop `binding_change_fields` info set
    /// in both languages (old→new transition, scope/device, change kind).
    #[test]
    fn binding_dialogs_carry_the_desktop_info_set() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        let k2 = Identity::generate();
        let (k1_id, k2_id) = two_key_root(&dir, &pem, &k1, &k2);
        let store = ks::read_store(dir.path()).unwrap();

        // First bind: current = the follow key (k2), target = k1.
        let plan = plan_binding_set(&store, SCOPE, "dev-9", &k1_id).unwrap();
        let zh = binding_set_dialog_message(&plan, true);
        assert!(zh.contains(&format!("范围：{SCOPE}")), "{zh}");
        assert!(zh.contains("设备：dev-9"), "{zh}");
        assert!(
            zh.contains(&format!(
                "当前密钥指纹：{}",
                display_fingerprint(plan.current.as_ref().unwrap())
            )),
            "{zh}"
        );
        assert!(
            zh.contains(&format!(
                "新绑定密钥指纹：{}",
                display_fingerprint(&plan.target)
            )),
            "{zh}"
        );
        assert!(zh.contains("首次绑定"), "{zh}");
        let en = binding_set_dialog_message(&plan, false);
        assert!(en.contains(&format!("Scope: {SCOPE}")), "{en}");
        assert!(en.contains("Device: dev-9"), "{en}");
        assert!(en.contains("Current key fingerprint: "), "{en}");
        assert!(en.contains("New binding key fingerprint: "), "{en}");
        assert!(en.contains("first binding"), "{en}");

        // Replace wording once a binding exists.
        apply_binding_set(dir.path(), &plan).unwrap();
        let after_bind = ks::read_store(dir.path()).unwrap();
        let replace = plan_binding_set(&after_bind, SCOPE, "dev-9", &k2_id).unwrap();
        assert_eq!(
            replace.old_binding.as_ref().map(|b| b.key_id.as_str()),
            Some(k1_id.as_str())
        );
        assert!(binding_set_dialog_message(&replace, true).contains("替换现有绑定"));
        assert!(binding_set_dialog_message(&replace, false).contains("replace existing binding"));

        // Clear: names the bound key AND the follow key it falls back to.
        let clear = plan_binding_clear(&after_bind, SCOPE, "dev-9")
            .unwrap()
            .expect("bound");
        let zh = binding_clear_dialog_message(&clear, true);
        assert!(zh.contains("范围："), "{zh}");
        assert!(zh.contains("设备：dev-9"), "{zh}");
        assert!(
            zh.contains(&format!(
                "当前绑定密钥指纹：{}",
                display_fingerprint(&clear.current)
            )),
            "{zh}"
        );
        assert!(
            zh.contains(&format!(
                "解除后跟随密钥指纹：{}",
                display_fingerprint(clear.follow.as_ref().unwrap())
            )),
            "{zh}"
        );
        let en = binding_clear_dialog_message(&clear, false);
        assert!(en.contains("follow after clearing"), "{en}");

        // Default switch: old default → new default.
        let dplan = plan_default_key_set(&after_bind, Some(&k2_id)).unwrap();
        let new_default_entry = match &dplan.target {
            DefaultKeyTarget::SwitchTo(entry) => entry,
            DefaultKeyTarget::RerootToLone { lone } => lone,
        };
        let zh = default_key_dialog_message(&dplan, true);
        assert!(
            zh.contains(&format!(
                "当前默认密钥指纹：{}",
                display_fingerprint(dplan.old_default_entry.as_ref().unwrap())
            )),
            "{zh}"
        );
        assert!(
            zh.contains(&format!(
                "新默认密钥指纹：{}",
                display_fingerprint(new_default_entry)
            )),
            "{zh}"
        );
        let en = default_key_dialog_message(&dplan, false);
        assert!(en.contains("New default key fingerprint: "), "{en}");
    }

    // ─── B2-b step 5: container unlock, slots, key info ─────────────────────

    use crate::identity_container as container;

    /// Seal `identity` into a real container at its key path with FAST
    /// in-window KDF params (the vector suite pins the generation params
    /// separately; these tests exercise the plumbing, not the KDF budget).
    /// Returns the keyId.
    fn seal_key_as_container(root: &Path, id: &Identity, passphrase: &str) -> String {
        let key_id = ks::key_id_of(id);
        let der = id.to_pkcs8_der().expect("pkcs8 der");
        let sealed = container::encrypt_with(
            passphrase,
            &der,
            &key_id,
            &id.public_key_bytes(),
            [0x11; container::SALT_LEN],
            [0x22; container::NONCE_LEN],
            container::ContainerParams {
                m_kib: container::MIN_M_KIB,
                t: 1,
                p: 1,
            },
        )
        .expect("seal container");
        std::fs::write(ks::key_file_path(root, &key_id), &sealed).unwrap();
        key_id
    }

    /// The full unlock chain: locked refusal → retryable wrong passphrase →
    /// unlock returns the registered line and caches the slot → subsequent
    /// sign/pubkey need no passphrase → view/info report unlocked; the slot
    /// is process state (a different slot table still prompts) and evicts.
    #[test]
    fn container_unlock_full_chain_and_slot_lifecycle() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        let passphrase = "unlock-vector-passphrase";
        assert_eq!(seal_key_as_container(dir.path(), &k2, passphrase), k2_id);
        mark_protected(dir.path(), &k2_id);
        let slots = fresh_slots();

        // Locked: the pubkey/sign paths refuse with the stable prompt code.
        let err = resolve_and_load(dir.path(), &pem, None, &slots).unwrap_err();
        assert_eq!(err, "passphrase_required");

        // Wrong passphrase: retryable (tag failure class).
        let store = ks::read_store(dir.path()).unwrap();
        let target = resolve_target_with(&store, None).unwrap();
        let err = unlock_target(dir.path(), &pem, &target, "wrong passphrase", &slots).unwrap_err();
        assert_eq!(err, "passphrase_invalid");

        // Still locked after the failure (a failed unlock publishes nothing).
        let view = registry_view(dir.path(), &slots).unwrap();
        let k2_view = view.keys.iter().find(|k| k.key_id == k2_id).unwrap();
        assert!(k2_view.encrypted);
        assert!(!k2_view.unlocked);

        // Correct passphrase: the registered public line comes back.
        let pubkey = unlock_target(dir.path(), &pem, &target, passphrase, &slots).unwrap();
        assert_eq!(pubkey, store_pubkey_line(dir.path(), &k2_id));
        assert_eq!(pubkey, ks::pubkey_ssh_line(&k2));
        // Interactive unlock stamp recorded (desktop KeySlot parity).
        assert!(slots.last_user_unlock_at(&k2_id).is_some());

        // Post-unlock: sign without a passphrase; verifies under k2, not k1.
        use ed25519_dalek::{Signature, VerifyingKey};
        let (target2, signer) = resolve_and_load(dir.path(), &pem, None, &slots).unwrap();
        assert!(matches!(&target2, TargetKey::Registered(e) if e.key_id == k2_id));
        let msg = b"post-unlock payload";
        let sig = Signature::from_slice(&signer.sign(msg)).unwrap();
        VerifyingKey::from_bytes(k2.public_key_bytes().as_slice().try_into().unwrap())
            .unwrap()
            .verify_strict(msg, &sig)
            .expect("unlocked key signs");
        assert!(
            VerifyingKey::from_bytes(k1.public_key_bytes().as_slice().try_into().unwrap())
                .unwrap()
                .verify_strict(msg, &sig)
                .is_err()
        );

        // View and info now report it unlocked; info carries the comment as
        // the display name (b2b §2 裁决③) and the SSH fingerprint.
        let view = registry_view(dir.path(), &slots).unwrap();
        let k2_view = view.keys.iter().find(|k| k.key_id == k2_id).unwrap();
        assert!(k2_view.unlocked);
        let info = get_identity_key_info(dir.path(), &pem, None, &slots).unwrap();
        assert_eq!(info.path, "second");
        assert_eq!(info.fingerprint, k2.ssh_fingerprint());
        assert!(info.encrypted);
        assert!(info.unlocked);

        // The slot is per-process state: another slot table still prompts.
        let other_slots = fresh_slots();
        let err = resolve_and_load(dir.path(), &pem, None, &other_slots).unwrap_err();
        assert_eq!(err, "passphrase_required");

        // Eviction (a registry mutation retiring the key) re-locks.
        slots.evict(&k2_id);
        let err = resolve_and_load(dir.path(), &pem, None, &slots).unwrap_err();
        assert_eq!(err, "passphrase_required");
    }

    /// Unlocking one key never unlocks another (per-keyId isolation).
    #[test]
    fn slots_are_isolated_per_key() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        seal_key_as_container(dir.path(), &k2, "k2-pass");
        mark_protected(dir.path(), &k2_id);

        // Replace the default with k1 so the implicit target is the OTHER
        // (plaintext) key, and unlock through a pinned k2 keyRef instead —
        // the only legal keyRef pointing at k2 after that.
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k2_id).unwrap();
        let version = registry::effective_version(&store, SCOPE, "dev-1");
        write_store_locked(dir.path(), &store);

        let slots = fresh_slots();
        let kr = keyref(SCOPE, "dev-1", Some(&k2_id), version);
        let line = unlock_target(
            dir.path(),
            &pem,
            &resolve_target(dir.path(), Some(&kr)).unwrap(),
            "k2-pass",
            &slots,
        )
        .unwrap();
        assert_eq!(line, ks::pubkey_ssh_line(&k2));
        assert!(slots.is_unlocked(&k2_id));
        // k1 was never unlocked (it is plaintext — needs no slot — and its
        // container-less path still loads straight from disk).
        assert!(!slots.is_unlocked(&ks::key_id_of(&k1)));
        // A bound-but-locked lookalike: a SECOND container key stays locked
        // even though k2 is unlocked.
        let k3 = Identity::generate();
        let k3_id = {
            let key_id = ks::key_id_of(&k3);
            std::fs::write(
                ks::key_file_path(dir.path(), &key_id),
                k3.to_pkcs8_pem().unwrap().as_bytes(),
            )
            .unwrap();
            let mut store = ks::read_store(dir.path()).unwrap();
            registry::register_entry(
                &mut store,
                IdentityKeyEntry {
                    key_id: key_id.clone(),
                    path: None,
                    pubkey_ssh: ks::pubkey_ssh_line(&k3),
                    comment: "third".to_string(),
                    created_at: 1,
                },
            )
            .unwrap();
            write_store_locked(dir.path(), &store);
            key_id
        };
        seal_key_as_container(dir.path(), &k3, "k3-pass");
        mark_protected(dir.path(), &k3_id);
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-3", &k3_id).unwrap();
        let v3 = registry::effective_version(&store, SCOPE, "dev-3");
        write_store_locked(dir.path(), &store);
        let kr3 = keyref(SCOPE, "dev-3", Some(&k3_id), v3);
        let err = resolve_and_load(dir.path(), &pem, Some(&kr3), &slots).unwrap_err();
        assert_eq!(
            err, "passphrase_required",
            "k3 stays locked while k2 is unlocked"
        );
    }

    /// Contract b2b §1.1 (勘误 C): the key FILE's form is authoritative; a
    /// stale marker — the set_protection crash window, where the key file
    /// rename landed but the marker write did not — self-heals under the
    /// §2 write lock instead of bricking a key no command can re-open.
    /// Both drift directions converge to the file's form on disk.
    #[test]
    fn protected_marker_mismatch_self_heals_to_file_form() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        let slots = fresh_slots();
        let store = ks::read_store(dir.path()).unwrap();
        let target = resolve_target_with(&store, None).unwrap();
        let k2_entry = |store: &RegistryStore| {
            store
                .keys
                .iter()
                .find(|k| k.key_id == k2_id)
                .unwrap()
                .clone()
        };

        // (a) crash after STRIP's file rename: file is the plaintext PEM,
        // marker still says container. Unlock takes the plaintext path
        // (idempotent success, no passphrase) and the marker converges to
        // absent on disk.
        mark_protected(dir.path(), &k2_id);
        let pubkey = unlock_target(dir.path(), &pem, &target, "any", &slots).unwrap();
        assert!(pubkey.starts_with("ssh-ed25519 "), "{pubkey}");
        assert!(
            !ks::read_protected_markers(dir.path())
                .unwrap()
                .contains_key(&k2_id),
            "marker must converge to the file's plaintext form"
        );

        // (b) crash after SEAL's file rename: file is a container, marker
        // still says plaintext. A cold load reports the container's own
        // state (passphrase_required — the prompt path), NOT
        // key_file_invalid; the correct passphrase unlocks and the marker
        // converges to true.
        seal_key_as_container(dir.path(), &k2, "some-pass");
        {
            let cleared = ks::ProtectedMarkers::new();
            let _guard = ks::identity_store_write_lock();
            ks::write_store_with_markers(
                dir.path(),
                &ks::read_store(dir.path()).unwrap(),
                &cleared,
            )
            .unwrap();
        }
        let store = ks::read_store(dir.path()).unwrap();
        let target = TargetKey::Registered(k2_entry(&store));
        let err = resolve_and_load(dir.path(), &pem, None, &slots).unwrap_err();
        assert_eq!(
            err, "passphrase_required",
            "file form drives the error class"
        );
        let err = unlock_target(dir.path(), &pem, &target, "WRONG", &slots).unwrap_err();
        assert_eq!(err, "passphrase_invalid", "{err}");
        unlock_target(dir.path(), &pem, &target, "some-pass", &slots).unwrap();
        assert!(
            ks::read_protected_markers(dir.path()).unwrap().get(&k2_id) == Some(&true),
            "marker must converge to the file's container form"
        );

        // The healed state is durable: a fresh load needs no heal and the
        // unlocked slot signs as the registered key.
        let slots2 = fresh_slots();
        let err = resolve_and_load(dir.path(), &pem, None, &slots2).unwrap_err();
        assert_eq!(err, "passphrase_required");
    }

    /// codex P1-1: the guarded entries resolve+load under the held §2 lock
    /// and behave exactly like their plain twins (the lock itself is the
    /// guarantee — no interleaving window by construction).
    #[test]
    fn guarded_resolve_and_unlock_mirror_the_plain_paths() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let slots = fresh_slots();
        let guarded = resolve_and_load_guarded(dir.path(), &pem, None, &slots).unwrap();
        assert_eq!(guarded.identity.public_key_bytes(), k1.public_key_bytes());
        // Guard still held here — the sign path uses it exactly like this.
        assert_eq!(guarded.identity.sign(b"m").to_vec(), k1.sign(b"m").to_vec());
        drop(guarded);

        // A sealed key unlocks through the guarded entry and publishes its slot.
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        seal_key_as_container(dir.path(), &k2, "pass-B");
        let store = ks::read_store(dir.path()).unwrap();
        let target = TargetKey::Registered(
            store
                .keys
                .iter()
                .find(|k| k.key_id == k2_id)
                .unwrap()
                .clone(),
        );
        drop(store);
        let line = unlock_target_guarded(dir.path(), &pem, None, "pass-B", &slots).unwrap();
        assert!(line.starts_with("ssh-ed25519 "), "{line}");
        // The lone-default resolution above was k1 (plaintext); unlocking k2
        // needs its own ref — drive it via the plain locked core.
        let slots2 = fresh_slots();
        unlock_target_locked(dir.path(), &pem, &target, "pass-B", &slots2).unwrap();
        assert!(slots2.load(&k2_id).is_some());
    }

    /// codex P1-2: an import captured against default X refuses when the
    /// default became Y mid-dialog — Y must survive untouched. The
    /// expectation comes from the REAL capture path (复审意见：手填期望值
    /// 在初始默认已漂移的世界里照样拒绝，证明不了漂移检测本身).
    #[test]
    fn import_replace_refuses_when_default_moved_since_expectation() {
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        // Capture exactly as the dialog flow does — in the INITIAL world
        // (default = k2, the second key).
        let expected = ImportExpectation::current(dir.path(), &pem).unwrap();
        let k1_id = {
            let store = ks::read_store(dir.path()).unwrap();
            store
                .keys
                .iter()
                .find(|k| k.key_id != k2_id)
                .unwrap()
                .key_id
                .clone()
        };
        // Mid-dialog: another window moves the default to k1.
        {
            let mut store = ks::read_store(dir.path()).unwrap();
            registry::set_default_key(&mut store, &k1_id).unwrap();
            write_store_locked(dir.path(), &store);
        }
        let err = apply_import_replace(
            dir.path(),
            &pem,
            &Identity::generate(),
            &fresh_slots(),
            &expected,
        )
        .unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        // BOTH keys survive — the import destroyed nothing.
        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(after.keys.len(), 2);
        assert!(ks::key_file_path(dir.path(), &k1_id).exists());
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
    }

    /// codex 复审 P2: the keyId round-trip (X→Y→X) still refuses — the
    /// expectation pins default_version too, so a default that moved twice
    /// is a moved default even though it landed back on the same key.
    #[test]
    fn import_replace_refuses_the_default_version_round_trip() {
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let expected = ImportExpectation::current(dir.path(), &pem).unwrap();
        let k1_id = {
            let store = ks::read_store(dir.path()).unwrap();
            store
                .keys
                .iter()
                .find(|k| k.key_id != k2_id)
                .unwrap()
                .key_id
                .clone()
        };
        // Mid-dialog: default k2 → k1 → back to k2. Same keyId as the
        // capture, but default_version moved twice.
        for target in [&k1_id, &k2_id] {
            let mut store = ks::read_store(dir.path()).unwrap();
            registry::set_default_key(&mut store, target).unwrap();
            write_store_locked(dir.path(), &store);
        }
        let err = apply_import_replace(
            dir.path(),
            &pem,
            &Identity::generate(),
            &fresh_slots(),
            &expected,
        )
        .unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(ks::read_store(dir.path()).unwrap().keys.len(), 2);
    }

    /// An EMPTY registry file (present but no keys): `ensure_migrated`
    /// becomes a no-op, so an apply-time pem mutation reaches the
    /// LegacyPem arm's FINGERPRINT comparison instead of being diverted
    /// through migration + the type-mismatch arm (codex 复审 P2 on the
    /// test design).
    fn plant_empty_registry(root: &Path) {
        write_store_locked(
            root,
            &RegistryStore {
                keys: Vec::new(),
                default_key_id: None,
                bindings: serde_json::Map::new(),
                default_version: 0,
                binding_versions: serde_json::Map::new(),
            },
        );
    }

    /// codex 复审 P1-2 (exact scenario): captured in a fresh install (no
    /// pem), a concurrent first-generation lands a pem mid-dialog — the
    /// apply must refuse instead of overwriting the key the approval never
    /// named.
    #[test]
    fn import_replace_refuses_when_a_pem_appeared_since_capture() {
        let (dir, pem) = setup_root();
        plant_empty_registry(dir.path());
        let expected = ImportExpectation::current(dir.path(), &pem).unwrap();
        assert_eq!(
            expected,
            ImportExpectation::LegacyPem { pem_fp: None },
            "empty registry, no pem"
        );
        // Mid-dialog: another operation first-generates the auto key.
        let generated = crate::identity::load_or_generate(&pem).unwrap();
        let err = apply_import_replace(
            dir.path(),
            &pem,
            &Identity::generate(),
            &fresh_slots(),
            &expected,
        )
        .unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        // The just-generated key survives byte-for-byte.
        assert_eq!(
            std::fs::read(&pem).unwrap(),
            generated.to_pkcs8_pem().unwrap().as_bytes()
        );
    }

    /// codex 复审 P1-2 (swapped pem): captured against legacy pem A, the
    /// file became pem B mid-dialog — refuse; B survives.
    #[test]
    fn import_replace_refuses_when_the_legacy_pem_was_swapped() {
        let (dir, pem) = setup_root();
        plant_empty_registry(dir.path());
        let k_a = Identity::generate();
        plant_pem(&pem, &k_a);
        let expected = ImportExpectation::current(dir.path(), &pem).unwrap();
        let k_b = Identity::generate();
        plant_pem(&pem, &k_b);
        let err = apply_import_replace(
            dir.path(),
            &pem,
            &Identity::generate(),
            &fresh_slots(),
            &expected,
        )
        .unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        assert_eq!(
            std::fs::read(&pem).unwrap(),
            k_b.to_pkcs8_pem().unwrap().as_bytes()
        );
    }

    /// codex 复审 P1: two concurrent first-key generations must converge on
    /// ONE key — the second caller into the lock adopts the first caller's
    /// file instead of overwriting it. Barrier-started so every thread is
    /// inside the race window (复审 P3: 无同步起跑时线程可能先后串行通
    /// 过，旧实现也绿), and the on-disk key must equal every return value.
    #[test]
    fn concurrent_first_generation_adopts_one_key() {
        let (dir, pem) = setup_root();
        let path = pem.clone();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let p = path.clone();
                let b = barrier.clone();
                std::thread::spawn(move || {
                    b.wait();
                    crate::identity::load_or_generate(&p).map(|id| id.public_key_bytes().to_vec())
                })
            })
            .collect();
        let keys: Vec<_> = handles
            .into_iter()
            .map(|h| {
                h.join()
                    .expect("thread panicked")
                    .expect("generation failed")
            })
            .collect();
        let on_disk = Identity::from_pkcs8_pem(&std::fs::read_to_string(&pem).unwrap())
            .unwrap()
            .public_key_bytes()
            .to_vec();
        assert!(
            keys.iter().all(|k| *k == on_disk),
            "every caller AND the disk must hold the SAME key"
        );
        drop(dir); // keep the TempDir alive through the assertions above
    }

    /// The guarded entry auto-generates a missing legacy pem UNDER the held
    /// lock (复审意见：guarded 集缺少缺失-PEM 场景).
    #[test]
    fn guarded_resolve_generates_a_missing_legacy_pem() {
        let (dir, pem) = setup_root();
        assert!(!pem.exists());
        let guarded = resolve_and_load_guarded(dir.path(), &pem, None, &fresh_slots()).unwrap();
        let generated = guarded.identity.public_key_bytes().to_vec();
        drop(guarded);
        assert!(pem.exists(), "the key file must be on disk after the load");
        assert_eq!(
            Identity::from_pkcs8_pem(&std::fs::read_to_string(&pem).unwrap())
                .unwrap()
                .public_key_bytes()
                .to_vec(),
            generated,
            "a follow-up load reads the SAME key the guarded entry returned"
        );
    }

    /// Token round-trip + strictness (codex 复审 P3): the declared shapes
    /// round-trip; extra fields and the old bare-string form refuse.
    #[test]
    fn import_expectation_token_round_trip_is_strict() {
        let cases = [
            ImportExpectation::LegacyPem { pem_fp: None },
            ImportExpectation::LegacyPem {
                pem_fp: Some("abc".to_string()),
            },
            ImportExpectation::DefaultKey {
                key_id: "k".to_string(),
                default_version: 7,
            },
        ];
        for case in cases {
            assert_eq!(
                ImportExpectation::from_token(&case.to_token()).unwrap(),
                case
            );
        }
        assert!(
            ImportExpectation::from_token(&serde_json::json!({"pem": null, "extra": 1})).is_err()
        );
        assert!(
            ImportExpectation::from_token(&serde_json::json!({"key": "k", "v": 1, "x": 2}))
                .is_err()
        );
        // The pre-strengthening bare-string form is gone for good.
        assert!(ImportExpectation::from_token(&serde_json::json!("some-key-id")).is_err());
    }

    /// codex P2: a structurally INVALID container (bad length here; the
    /// vector matrix pins the other shapes) surfaces the non-retryable
    /// key_file_invalid on load — BEFORE any passphrase prompt.
    #[test]
    fn corrupt_container_is_key_file_invalid_before_any_prompt() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = ks::key_id_of(&id);
        std::fs::write(
            ks::key_file_path(dir.path(), &key_id),
            b"OMTK\x01\x01garbage",
        )
        .unwrap();
        mark_protected(dir.path(), &key_id);
        let err = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap_err();
        assert!(err.starts_with("key_file_invalid"), "{err}");
    }

    /// codex P2 (§4.4): an already-migrated registry whose entry lost its
    /// key file is corruption — the migration refuses instead of reporting
    /// a healthy AlreadyMigrated.
    #[test]
    fn migration_refuses_registry_with_missing_key_file() {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let key_id = ks::key_id_of(&id);
        std::fs::remove_file(ks::key_file_path(dir.path(), &key_id)).unwrap();
        let err = ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap_err();
        assert!(err.contains("no key file"), "{err}");
        assert!(err.contains(&key_id), "{err}");
    }

    /// A container sealed for key A cannot publish a slot under key B's
    /// entry even if the file lands in B's path: the AAD binds the identity
    /// and the post-decrypt check pins the halves together.
    #[test]
    fn container_of_another_key_cannot_unlock_under_this_entry() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        // A container sealed for k1's identity, planted at k2's path.
        seal_key_as_container(dir.path(), &k1, "k1-pass");
        std::fs::rename(
            ks::key_file_path(dir.path(), &ks::key_id_of(&k1)),
            ks::key_file_path(dir.path(), &k2_id),
        )
        .unwrap();
        mark_protected(dir.path(), &k2_id);

        let store = ks::read_store(dir.path()).unwrap();
        let target = resolve_target_with(&store, None).unwrap();
        let err = unlock_target(dir.path(), &pem, &target, "k1-pass", &fresh_slots()).unwrap_err();
        assert!(err.starts_with("passphrase_invalid"), "{err}");
    }

    /// Plaintext keys unlock idempotently (no passphrase exists to check);
    /// the legacy pem target keeps its historical behavior.
    #[test]
    fn plaintext_and_legacy_unlocks_are_idempotent_success() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let slots = fresh_slots();
        let store = ks::read_store(dir.path()).unwrap();
        let target = resolve_target_with(&store, None).unwrap();
        let line = unlock_target(dir.path(), &pem, &target, "any passphrase", &slots).unwrap();
        assert_eq!(line, ks::pubkey_ssh_line(&k1));
        assert!(
            !slots.is_unlocked(&ks::key_id_of(&k1)),
            "plaintext keys load from disk; no slot needed"
        );

        // Legacy pem target (registry empty): unlock names its line too.
        let (dir2, pem2) = setup_root();
        let id2 = Identity::generate();
        plant_pem(&pem2, &id2);
        let target = resolve_target(dir2.path(), None).unwrap();
        assert!(matches!(target, TargetKey::LegacyPem));
        let line = unlock_target(dir2.path(), &pem2, &target, "ignored", &slots).unwrap();
        assert_eq!(line, ks::pubkey_ssh_line(&id2));
    }

    /// Unlocking is NOT a read-only operation: the context guard applies,
    /// and a keyRef unlock validates its snapshot exactly like sign/pubkey.
    #[test]
    fn unlock_resolves_through_the_keyref_guards() {
        let (dir, pem) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem, &k1);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        seal_key_as_container(dir.path(), &k2, "k2-pass");
        mark_protected(dir.path(), &k2_id);
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k2_id).unwrap();
        let version = registry::effective_version(&store, SCOPE, "dev-1");
        write_store_locked(dir.path(), &store);

        let slots = fresh_slots();
        // No keyRef while a binding exists: context required.
        let err = resolve_target(dir.path(), None).unwrap_err();
        assert!(err.starts_with("identity_context_required"), "{err}");
        // Stale snapshot: binding changed.
        let stale = keyref(SCOPE, "dev-1", Some(&k2_id), version - 1);
        let err = resolve_target(dir.path(), Some(&stale)).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        // Fresh snapshot unlocks the bound key.
        let fresh = keyref(SCOPE, "dev-1", Some(&k2_id), version);
        let target = resolve_target(dir.path(), Some(&fresh)).unwrap();
        let line = unlock_target(dir.path(), &pem, &target, "k2-pass", &slots).unwrap();
        assert_eq!(line, ks::pubkey_ssh_line(&k2));
        assert!(slots.is_unlocked(&k2_id));
    }

    /// `get_identity_key_info`: legacy and registered shapes, the comment as
    /// display name, and the deliberate descriptive bypass of the context
    /// guard (the prompt must NAME the key even while bindings exist).
    #[test]
    fn get_identity_key_info_shapes_and_descriptive_guard_bypass() {
        // Legacy target on a fresh install (detect only — nothing generated).
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        let info = get_identity_key_info(dir.path(), &pem, None, &fresh_slots()).unwrap();
        assert_eq!(info.path, "identity.pem");
        assert_eq!(info.fingerprint, id.ssh_fingerprint());
        assert!(!info.encrypted);
        assert!(!info.unlocked);

        // Registered target: comment as the display name; a keyRef resolves
        // through the snapshot validation (stale → binding changed).
        let (dir2, pem2) = setup_root();
        let k1 = Identity::generate();
        plant_pem(&pem2, &k1);
        ks::migrate_legacy_identity_pem(dir2.path(), &pem2).unwrap();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir2.path(), &k2);
        let mut store = ks::read_store(dir2.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k2_id).unwrap();
        let version = registry::effective_version(&store, SCOPE, "dev-1");
        write_store_locked(dir2.path(), &store);

        // With a binding present the guarded reads refuse…
        let err = resolve_target(dir2.path(), None).unwrap_err();
        assert!(err.starts_with("identity_context_required"), "{err}");
        // …but the DESCRIPTIVE info query bypasses the guard (desktop
        // parity) and names the implicit default key.
        let slots = fresh_slots();
        let info = get_identity_key_info(dir2.path(), &pem2, None, &slots).unwrap();
        assert_eq!(info.path, "second");
        assert_eq!(info.fingerprint, k2.ssh_fingerprint());
        assert!(!info.encrypted);
        assert!(!info.unlocked);

        // A stale keyRef still validates: the info must not describe a key
        // the caller's snapshot no longer pins.
        let stale = keyref(SCOPE, "dev-1", Some(&k2_id), version - 1);
        let err = get_identity_key_info(dir2.path(), &pem2, Some(&stale), &slots).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
        let fresh = keyref(SCOPE, "dev-1", Some(&k2_id), version);
        let info = get_identity_key_info(dir2.path(), &pem2, Some(&fresh), &slots).unwrap();
        assert_eq!(info.fingerprint, k2.ssh_fingerprint());

        // The {global:true} sentinel is an explicit context (allowed).
        let info = get_identity_key_info(
            dir2.path(),
            &pem2,
            Some(&KeyRefParams {
                global: true,
                ..Default::default()
            }),
            &slots,
        )
        .unwrap();
        assert_eq!(info.fingerprint, k2.ssh_fingerprint());
    }

    // ─── B2-b step 6: key lifecycle commands ─────────────────────────────────

    fn protect(passphrase: Option<&str>, none_explicit: bool) -> ProtectParams {
        ProtectParams {
            passphrase: passphrase.map(str::to_string),
            none_explicit,
        }
    }

    /// A migrated single-key root (the common post-upgrade state).
    fn migrated_root() -> (TempDir, std::path::PathBuf, Identity) {
        let (dir, pem) = setup_root();
        let id = Identity::generate();
        plant_pem(&pem, &id);
        ks::migrate_legacy_identity_pem(dir.path(), &pem).unwrap();
        (dir, pem, id)
    }

    /// A two-key root with the second key plaintext: (k1 migrated lone, k2
    /// explicit default) — the removal/protection-friendly shape.
    fn two_key_default_second() -> (TempDir, std::path::PathBuf, Identity, Identity, String) {
        let (dir, pem, k1) = migrated_root();
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        (dir, pem, k1, k2, k2_id)
    }

    #[test]
    fn protect_params_pin_the_explicit_choice() {
        assert_eq!(
            protect(Some("pass"), false).resolve().unwrap(),
            Some("pass".to_string())
        );
        assert_eq!(protect(None, true).resolve().unwrap(), None);
        // Both arms, neither arm, and an empty passphrase are all bad requests.
        for bad in [
            protect(Some("pass"), true),
            protect(None, false),
            protect(Some(""), false),
        ] {
            assert!(bad.resolve().is_err(), "{bad:?} must be refused");
        }
        // camelCase payload shape (the command arg form).
        let parsed: ProtectParams =
            serde_json::from_value(serde_json::json!({ "noneExplicit": true })).unwrap();
        assert_eq!(parsed.resolve().unwrap(), None);
    }

    #[test]
    fn generate_unprotected_confirms_and_writes_plaintext() {
        let (dir, pem, k1) = migrated_root();
        let plan =
            plan_key_generate(dir.path(), &pem, Some("  laptop  "), &protect(None, true)).unwrap();
        assert!(plan.needs_confirm, "the unprotected arm must pass a dialog");
        assert_eq!(plan.comment, "laptop");
        // A declined confirmation writes nothing (plans are pure prep).
        assert!(!ks::key_file_path(dir.path(), &plan.key_id).exists());
        assert_eq!(ks::read_store(dir.path()).unwrap().keys.len(), 1);

        let key_id = apply_key_generate(dir.path(), &pem, &plan).unwrap();
        assert_eq!(key_id, plan.key_id);
        // Plaintext PEM form (no OMTK head), registered with the comment,
        // and the OLD key became the explicit default (invariant fixup:
        // registering never re-roots the follower identity).
        let bytes = std::fs::read(ks::key_file_path(dir.path(), &key_id)).unwrap();
        assert!(bytes.starts_with(b"-----BEGIN"));
        assert!(!container::is_container(&bytes));
        let stored = Identity::from_pkcs8_pem(std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert_eq!(stored.fingerprint(), plan.identity.fingerprint());
        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 2);
        let entry = store.keys.iter().find(|k| k.key_id == key_id).unwrap();
        assert_eq!(entry.comment, "laptop");
        assert_eq!(
            store.default_key_id.as_deref(),
            Some(ks::key_id_of(&k1).as_str())
        );
        assert!(!ks::read_protected_markers(dir.path())
            .unwrap()
            .contains_key(&key_id));
        // The implicit default is still the OLD key — nothing re-rooted.
        let (target, loaded) = resolve_and_load(dir.path(), &pem, None, &fresh_slots()).unwrap();
        assert_eq!(target_key_id(&target), ks::key_id_of(&k1));
        assert_eq!(loaded.fingerprint(), k1.fingerprint());
    }

    #[test]
    fn generate_protected_seals_a_container_without_dialog() {
        let (dir, pem, _k1) = migrated_root();
        let plan =
            plan_key_generate(dir.path(), &pem, None, &protect(Some("gen-pass"), false)).unwrap();
        assert!(
            !plan.needs_confirm,
            "the protected arm adds a key, re-roots nothing"
        );

        let key_id = apply_key_generate(dir.path(), &pem, &plan).unwrap();
        let bytes = std::fs::read(ks::key_file_path(dir.path(), &key_id)).unwrap();
        assert!(container::is_container(&bytes), "OMTK head expected");
        assert!(ks::read_protected_markers(dir.path()).unwrap().get(&key_id) == Some(&true));
        // The sealed key unlocks with the passphrase through the real path.
        let slots = fresh_slots();
        let store = ks::read_store(dir.path()).unwrap();
        let entry = store.keys.iter().find(|k| k.key_id == key_id).unwrap();
        let line = unlock_target(
            dir.path(),
            &pem,
            &TargetKey::Registered(entry.clone()),
            "gen-pass",
            &slots,
        )
        .unwrap();
        assert_eq!(line, ks::pubkey_ssh_line(&plan.identity));
    }

    #[test]
    fn generate_into_unmigrated_root_migrates_the_pem_first() {
        let (dir, pem) = setup_root();
        let legacy = Identity::generate();
        plant_pem(&pem, &legacy);
        // No boot migration has run (the first-boot window).
        assert!(!ks::registry_path(dir.path()).exists());

        let plan = plan_key_generate(dir.path(), &pem, None, &protect(None, true)).unwrap();
        apply_key_generate(dir.path(), &pem, &plan).unwrap();

        // The pem key was migrated in (never abandoned), the pem itself is
        // intact, and it stayed the effective default.
        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 2);
        assert_eq!(
            store.default_key_id.as_deref(),
            Some(ks::key_id_of(&legacy).as_str())
        );
        assert!(pem.exists());
        assert_eq!(
            std::fs::read(&pem).unwrap(),
            legacy.to_pkcs8_pem().unwrap().as_bytes()
        );
    }

    #[test]
    fn import_registers_new_keys_in_both_forms_and_refuses_duplicates() {
        let (dir, pem, _k1) = migrated_root();
        let imported = Identity::generate();

        // PEM form.
        let plan = plan_key_import(
            dir.path(),
            &pem,
            &imported.to_pkcs8_pem().unwrap(),
            Some("from pem"),
            Some(&protect(Some("i-pass"), false)),
            None,
        )
        .unwrap();
        assert!(plan.fingerprint == imported.ssh_fingerprint());
        assert!(
            !ks::key_file_path(dir.path(), &plan.key_id).exists(),
            "declined import writes nothing"
        );
        apply_key_import(dir.path(), &pem, &plan).unwrap();
        assert!(container::is_container(
            &std::fs::read(ks::key_file_path(dir.path(), &plan.key_id)).unwrap()
        ));

        // JWK form, unprotected (protect omitted → plaintext + warned dialog).
        let second = Identity::generate();
        let plan2 = plan_key_import(
            dir.path(),
            &pem,
            &second.to_webcrypto_jwk().to_string(),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(plan2.fingerprint, second.ssh_fingerprint());
        apply_key_import(dir.path(), &pem, &plan2).unwrap();
        assert!(ks::key_file_path(dir.path(), &plan2.key_id).exists());

        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 3);

        // Re-importing the same public key is refused — never an overwrite,
        // never a second file.
        let err = plan_key_import(
            dir.path(),
            &pem,
            &imported.to_pkcs8_pem().unwrap(),
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(err.starts_with("identity_key_already_registered"), "{err}");
        let err = plan_key_import(
            dir.path(),
            &pem,
            &second.to_webcrypto_jwk().to_string(),
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(err.starts_with("identity_key_already_registered"), "{err}");
        assert_eq!(ks::read_store(dir.path()).unwrap().keys.len(), 3);
    }

    #[test]
    fn import_bad_input_is_refused_before_anything() {
        let (dir, pem, _k1) = migrated_root();
        let registry_before = std::fs::read(ks::registry_path(dir.path())).unwrap();
        for bad in ["", "   ", "not a key at all", "{\"kty\":\"EC\"}", "[1,2,3]"] {
            let err = plan_key_import(dir.path(), &pem, bad, None, None, None).unwrap_err();
            assert!(!err.is_empty(), "{bad:?} must be refused");
        }
        assert_eq!(
            std::fs::read(ks::registry_path(dir.path())).unwrap(),
            registry_before,
            "a refused import writes nothing"
        );
    }

    #[test]
    fn registering_a_second_key_keeps_follower_snapshots_valid() {
        // The implicit-default fixup must pin the previous lone key WITHOUT
        // re-versioning the world: a bump here used to stale every following
        // page's snapshot as identity_binding_changed right after a
        // successful import (the effective key never moved).
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        // A page snapshot taken while k1 was the implicit lone default.
        let store = ks::read_store(dir.path()).unwrap();
        let version = registry::effective_version(&store, SCOPE, "dev-1");
        let snap = keyref(SCOPE, "dev-1", Some(&k1_id), version);

        let imported = Identity::generate();
        let plan = plan_key_import(
            dir.path(),
            &pem,
            &imported.to_pkcs8_pem().unwrap(),
            None,
            None,
            None,
        )
        .unwrap();
        apply_key_import(dir.path(), &pem, &plan).unwrap();

        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(store.default_key_id.as_deref(), Some(k1_id.as_str()));
        // The pre-import snapshot still resolves — no spurious drift.
        let target = resolve_target(dir.path(), Some(&snap)).unwrap();
        assert_eq!(target_key_id(&target), k1_id);

        // The same fixup on the generate path behaves identically.
        let gplan = plan_key_generate(
            dir.path(),
            &pem,
            None,
            &protect(Some("g-pass"), false),
        )
        .unwrap();
        apply_key_generate(dir.path(), &pem, &gplan).unwrap();
        assert_eq!(
            target_key_id(&resolve_target(dir.path(), Some(&snap)).unwrap()),
            k1_id
        );

        // A REAL default switch still invalidates the snapshot (the guard's
        // whole point — the fixup must not weaken it).
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_default_key(&mut store, &plan.key_id).unwrap();
        let markers = ks::read_protected_markers(dir.path()).unwrap();
        ks::write_store_with_markers(dir.path(), &store, &markers).unwrap();
        let err = resolve_target(dir.path(), Some(&snap)).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
    }

    #[test]
    fn openssh_private_key_imports_plain_and_encrypted() {
        use rand_core::OsRng;
        use ssh_key::private::{Ed25519Keypair, KeypairData};
        let (dir, pem, _k1) = migrated_root();

        let make_arm = |comment: &str| {
            let keypair = Ed25519Keypair::random(&mut OsRng);
            let ssh_priv = ssh_key::PrivateKey::new(
                KeypairData::Ed25519(keypair),
                format!("openssh-import-{comment}"),
            )
            .unwrap();
            let arm = ssh_priv.to_openssh(ssh_key::LineEnding::LF).unwrap();
            let pubkey = ssh_priv.public_key().to_openssh().unwrap();
            let fingerprint = ssh_priv
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string();
            (arm, pubkey, fingerprint)
        };

        // Plaintext arm imports without a passphrase and matches the source
        // key's fingerprint.
        let (arm, src_pub, fingerprint) = make_arm("plain");
        assert!(arm.contains("BEGIN OPENSSH PRIVATE KEY"));
        let plan =
            plan_key_import(dir.path(), &pem, &arm, Some("openssh plain"), None, None).unwrap();
        assert_eq!(plan.fingerprint, fingerprint);
        apply_key_import(dir.path(), &pem, &plan).unwrap();
        let store = ks::read_store(dir.path()).unwrap();
        let entry = store.keys.iter().find(|k| k.key_id == plan.key_id).unwrap();
        // The registered public line IS the source public key (comment apart:
        // the registry stores the comment separately, so compare the key
        // material via the fingerprint).
        let registered = ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh).unwrap();
        assert_eq!(
            registered.fingerprint(ssh_key::HashAlg::Sha256).to_string(),
            ssh_key::PublicKey::from_openssh(&src_pub)
                .unwrap()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string()
        );

        // Sealed arm: no passphrase → passphrase_required, wrong →
        // passphrase_invalid, correct → imports the same key material.
        let keypair = Ed25519Keypair::random(&mut OsRng);
        let sealed = ssh_key::PrivateKey::new(
            KeypairData::Ed25519(keypair),
            "openssh-import-sealed",
        )
        .unwrap();
        let sealed_fingerprint = sealed
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        let enc_arm = sealed
            .encrypt(&mut OsRng, "top-secret")
            .unwrap()
            .to_openssh(ssh_key::LineEnding::LF)
            .unwrap();
        let err =
            plan_key_import(dir.path(), &pem, &enc_arm, None, None, None).unwrap_err();
        assert_eq!(err, "passphrase_required");
        let err =
            plan_key_import(dir.path(), &pem, &enc_arm, None, None, Some("wrong")).unwrap_err();
        assert_eq!(err, "passphrase_invalid");
        let plan = plan_key_import(
            dir.path(),
            &pem,
            &enc_arm,
            Some("openssh sealed"),
            None,
            Some("top-secret"),
        )
        .unwrap();
        assert_eq!(plan.fingerprint, sealed_fingerprint);
        apply_key_import(dir.path(), &pem, &plan).unwrap();
    }

    #[test]
    fn remove_refuses_bound_and_default_keys() {
        let (dir, _pem, k1, _k2, k2_id) = two_key_default_second();

        // Explicit default (k2) is refused.
        let store = ks::read_store(dir.path()).unwrap();
        let err = plan_key_remove(&store, &k2_id).unwrap_err();
        assert!(err.starts_with("identity_default_key_in_use"), "{err}");

        // A binding referencing k1 refuses it too.
        let mut bound = store.clone();
        registry::set_binding(&mut bound, SCOPE, "dev-1", &ks::key_id_of(&k1)).unwrap();
        write_store_locked(dir.path(), &bound);
        let store = ks::read_store(dir.path()).unwrap();
        let err = plan_key_remove(&store, &ks::key_id_of(&k1)).unwrap_err();
        assert!(err.starts_with("identity_key_in_use"), "{err}");

        // The implicit lone key (single-key compat state) is also the
        // effective default — refused with the reset hint.
        let (dir2, _pem2, solo) = migrated_root();
        let store2 = ks::read_store(dir2.path()).unwrap();
        let err = plan_key_remove(&store2, &ks::key_id_of(&solo)).unwrap_err();
        assert!(err.starts_with("identity_default_key_in_use"), "{err}");

        // Unknown keyId.
        let err = plan_key_remove(&store, "ghost").unwrap_err();
        assert_eq!(err, "identity_key_not_found");
    }

    #[test]
    fn set_comment_renames_without_reversioning() {
        let (dir, _pem, k1, _k2, _k2_id) = two_key_default_second();
        let k1_id = ks::key_id_of(&k1);
        // Pin a device binding so the snapshot check below exercises the
        // exact registry-changed false-alarm class (a bound page holding a
        // pre-rename (keyId, version) snapshot).
        let store = ks::read_store(dir.path()).unwrap();
        let mut bound = store.clone();
        registry::set_binding(&mut bound, SCOPE, "dev-1", &k1_id).unwrap();
        write_store_locked(dir.path(), &bound);
        let store = ks::read_store(dir.path()).unwrap();
        let before = store
            .keys
            .iter()
            .find(|k| k.key_id == k1_id)
            .unwrap()
            .clone();
        let before_default_version = store.default_version;
        let before_binding_version = registry::effective_version(&store, SCOPE, "dev-1");

        let plan = plan_key_set_comment(&store, &k1_id, Some("  renamed key  ")).unwrap();
        assert_eq!(plan.comment, "renamed key");
        apply_key_set_comment(dir.path(), &plan).unwrap();

        let after = ks::read_store(dir.path()).unwrap();
        let entry = after.keys.iter().find(|k| k.key_id == k1_id).unwrap();
        assert_eq!(entry.comment, "renamed key");
        // Display-only: the key material and every version stay put —
        // pre-rename snapshots must keep validating (the registry-changed
        // false-alarm class the key-mgmt batch fixed).
        assert_eq!(entry.pubkey_ssh, before.pubkey_ssh);
        assert_eq!(after.default_version, before_default_version);
        assert_eq!(
            registry::effective_version(&after, SCOPE, "dev-1"),
            before_binding_version
        );
        // The bound page's pre-rename snapshot still validates end to end.
        registry::validate_snapshot(&after, SCOPE, "dev-1", Some(&k1_id), before_binding_version)
            .unwrap();
    }

    #[test]
    fn set_comment_refuses_unknown_key_and_bad_shape() {
        let (dir, _pem, _k1, _k2, _k2_id) = two_key_default_second();
        let store = ks::read_store(dir.path()).unwrap();
        let some_key = store.keys[0].key_id.clone();

        let err = plan_key_set_comment(&store, "ghost", Some("x")).unwrap_err();
        assert_eq!(err, "identity_key_not_found");
        let err = plan_key_set_comment(&store, &some_key, Some("a\nb")).unwrap_err();
        assert!(err.contains("newlines"), "{err}");
        let long = "x".repeat(129);
        let err = plan_key_set_comment(&store, &some_key, Some(&long)).unwrap_err();
        assert!(err.contains("too long"), "{err}");
        // None normalizes to "" — clearing the display name is legal, and
        // the cleared value actually lands on disk.
        let plan = plan_key_set_comment(&store, &some_key, None).unwrap();
        assert_eq!(plan.comment, "");
        apply_key_set_comment(dir.path(), &plan).unwrap();
        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(
            after.keys.iter().find(|k| k.key_id == some_key).unwrap().comment,
            ""
        );
    }

    #[test]
    fn remove_deletes_file_entry_marker_and_slot() {
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let k1_id = ks::key_id_of(&k1);
        // Make k1 a sealed container WITH an unlock slot — removal must clear
        // both the marker and the in-process slot.
        seal_key_as_container(dir.path(), &k1, "k1-pass");
        mark_protected(dir.path(), &k1_id);
        let slots = fresh_slots();
        let store = ks::read_store(dir.path()).unwrap();
        let entry = store.keys.iter().find(|k| k.key_id == k1_id).unwrap();
        unlock_target(
            dir.path(),
            &pem,
            &TargetKey::Registered(entry.clone()),
            "k1-pass",
            &slots,
        )
        .unwrap();
        assert!(slots.is_unlocked(&k1_id));

        // k2 is the default; k1 is unbound → removable.
        let plan = plan_key_remove(&store, &k1_id).unwrap();
        assert!(plan.fingerprint == k1.ssh_fingerprint());
        apply_key_remove(dir.path(), &pem, &plan, &slots).unwrap();

        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(after.keys.len(), 1);
        assert!(after.keys.iter().all(|k| k.key_id != k1_id));
        assert!(!ks::key_file_path(dir.path(), &k1_id).exists());
        assert!(!ks::read_protected_markers(dir.path())
            .unwrap()
            .contains_key(&k1_id));
        assert!(
            !slots.is_unlocked(&k1_id),
            "the removed key's slot must evict"
        );
        // The default key still loads.
        assert!(resolve_and_load(dir.path(), &pem, None, &slots).is_ok());
    }

    /// Plan helper: the real set-protection flow's plan half.
    fn protection_plan(
        dir: &TempDir,
        key_id: &str,
        protect: &ProtectParams,
        current: Option<&str>,
    ) -> Option<KeyProtectionPlan> {
        let store = ks::read_store(dir.path()).unwrap();
        plan_key_set_protection(dir.path(), &store, key_id, protect, current).unwrap()
    }

    #[test]
    fn set_protection_seals_strips_and_rotates() {
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let k1_id = ks::key_id_of(&k1);

        // (1) plaintext → container: no dialog class, no current passphrase.
        let plan = protection_plan(&dir, &k1_id, &protect(Some("first-pass"), false), None)
            .expect("seal plan");
        assert!(matches!(plan.change, ProtectionChange::Seal { .. }));
        apply_key_set_protection(dir.path(), &plan, None).unwrap();
        assert!(container::is_container(
            &std::fs::read(ks::key_file_path(dir.path(), &k1_id)).unwrap()
        ));
        assert!(ks::read_protected_markers(dir.path()).unwrap().get(&k1_id) == Some(&true));

        // (2) passphrase rotation: wrong current passphrase is refused at
        // plan time (fail fast, no dialog, nothing written).
        let err = plan_key_set_protection(
            dir.path(),
            &ks::read_store(dir.path()).unwrap(),
            &k1_id,
            &protect(Some("rotated"), false),
            Some("WRONG"),
        )
        .unwrap_err();
        assert_eq!(err, "passphrase_invalid");
        // Missing current passphrase is refused with the stable code.
        let err = plan_key_set_protection(
            dir.path(),
            &ks::read_store(dir.path()).unwrap(),
            &k1_id,
            &protect(Some("rotated"), false),
            None,
        )
        .unwrap_err();
        assert!(err.starts_with("passphrase_required"), "{err}");
        // Correct rotation applies.
        let plan = protection_plan(
            &dir,
            &k1_id,
            &protect(Some("rotated"), false),
            Some("first-pass"),
        )
        .expect("rotate plan");
        apply_key_set_protection(dir.path(), &plan, Some("first-pass")).unwrap();
        let store = ks::read_store(dir.path()).unwrap();
        let entry = store
            .keys
            .iter()
            .find(|k| k.key_id == k1_id)
            .unwrap()
            .clone();
        assert_eq!(
            unlock_target(
                dir.path(),
                &pem,
                &TargetKey::Registered(entry),
                "rotated",
                &fresh_slots()
            )
            .unwrap(),
            ks::pubkey_ssh_line(&k1),
            "the rotated container opens with the NEW passphrase"
        );

        // (3) strip: confirm-class plan, correct current passphrase required.
        let plan = protection_plan(&dir, &k1_id, &protect(None, true), Some("rotated"))
            .expect("strip plan");
        assert!(matches!(plan.change, ProtectionChange::Strip));
        apply_key_set_protection(dir.path(), &plan, Some("rotated")).unwrap();
        let bytes = std::fs::read(ks::key_file_path(dir.path(), &k1_id)).unwrap();
        assert!(bytes.starts_with(b"-----BEGIN"));
        assert!(!ks::read_protected_markers(dir.path())
            .unwrap()
            .contains_key(&k1_id));
        // Stripped key loads without any passphrase.
        let store = ks::read_store(dir.path()).unwrap();
        let entry = store
            .keys
            .iter()
            .find(|k| k.key_id == k1_id)
            .unwrap()
            .clone();
        let _ = unlock_target(
            dir.path(),
            &pem,
            &TargetKey::Registered(entry),
            "ignored",
            &fresh_slots(),
        )
        .unwrap();

        // (4) strip of an already-plaintext key is a no-op plan.
        assert!(protection_plan(&dir, &k1_id, &protect(None, true), None).is_none());
    }

    /// 勘误 C on the PLAN/APPLY path: a stale marker (crash window) heals
    /// inside the set_protection flow itself — plan proceeds against the
    /// file's real form and apply's locked reconcile converges the marker
    /// in the same transaction. Refusing here would leave a
    /// material-intact key with no repair command at all.
    #[test]
    fn set_protection_heals_stale_marker_in_transaction() {
        let (dir, _pem, _k1, _k2, k2_id) = two_key_default_second();
        // Crash after STRIP's file rename: file is the plaintext PEM,
        // marker still says container.
        mark_protected(dir.path(), &k2_id);
        let plan = protection_plan(&dir, &k2_id, &protect(Some("x-pass"), false), None)
            .expect("seal plan must proceed on the healed state");
        assert!(matches!(plan.change, ProtectionChange::Seal { .. }));
        // Apply runs the LOCKED reconcile core (a deadlock or a refusal
        // here would both fail the test).
        apply_key_set_protection(dir.path(), &plan, None).unwrap();
        assert!(container::is_container(
            &std::fs::read(ks::key_file_path(dir.path(), &k2_id)).unwrap()
        ));
        assert!(ks::read_protected_markers(dir.path()).unwrap().get(&k2_id) == Some(&true));
    }

    #[test]
    fn reset_refuses_bound_default_and_replaces_lone_default() {
        // (1) bound default → refused before any dialog.
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k1_id).unwrap();
        write_store_locked(dir.path(), &store);
        let err = plan_reset_identity(dir.path(), &pem).unwrap_err();
        assert!(err.starts_with("identity_key_in_use"), "{err}");
        assert_eq!(ks::read_store(dir.path()).unwrap().keys.len(), 1);

        // (2) lone implicit default → replaced, shape preserved, old key gone.
        let (dir2, pem2, k2) = migrated_root();
        let k2_id = ks::key_id_of(&k2);
        let slots = fresh_slots();
        // Give the old key an unlock slot — reset must evict it.
        slots.publish(&k2_id, k2.clone());

        let plan = plan_reset_identity(dir2.path(), &pem2).unwrap();
        assert!(plan.current_fingerprint == k2.ssh_fingerprint());
        assert!(matches!(plan.target, ResetPlanTarget::DefaultKey { .. }));
        // Declined: nothing written.
        assert_eq!(ks::read_store(dir2.path()).unwrap().keys.len(), 1);
        assert!(ks::key_file_path(dir2.path(), &k2_id).exists());
        let version_before = ks::read_store(dir2.path()).unwrap().default_version;

        let fresh = apply_reset_identity(dir2.path(), &pem2, &plan, &slots).unwrap();
        let fresh_id = ks::key_id_of(&fresh);
        let after = ks::read_store(dir2.path()).unwrap();
        assert_eq!(after.keys.len(), 1, "lone shape preserved");
        assert_eq!(after.keys[0].key_id, fresh_id);
        assert_eq!(after.default_key_id, None, "implicit state preserved");
        assert!(
            after.default_version > version_before,
            "followers re-versioned"
        );
        assert!(!ks::key_file_path(dir2.path(), &k2_id).exists());
        assert!(
            !slots.is_unlocked(&k2_id),
            "the destroyed key's slot must evict"
        );
        // identity.pem is UNTOUCHED (the read-only rollback anchor, §4.5).
        assert_eq!(
            std::fs::read(&pem2).unwrap(),
            k2.to_pkcs8_pem().unwrap().as_bytes()
        );
        // The fresh key is the working identity and signs.
        let (_target, loaded) = resolve_and_load(dir2.path(), &pem2, None, &slots).unwrap();
        assert_eq!(loaded.fingerprint(), fresh.fingerprint());
        assert_eq!(
            fresh.public_key().algorithm(),
            IdentitySignatureAlgorithm::EcdsaP384Sha384
        );
        assert!(
            fresh
                .public_key()
                .verify(b"reset-payload", &loaded.sign(b"reset-payload")),
            "the reset key signs"
        );
    }

    // ─── codex r1（issue #16 W5-09 修复批）──────────────────────────────────

    /// The explicit identity replacement (reset / import-replace) and the
    /// explicit key removal must arm the registry-carried PEM-retirement
    /// evidence for the boot scan — the scan itself never infers intent from
    /// a missing registry entry (codex r1). Structural pin on both apply
    /// halves: the apply must call the arm helper AND commit the evidence
    /// with the registry write itself (codex r4: same atomic commit).
    #[test]
    fn explicit_identity_replacement_arms_the_pem_retirement_evidence() {
        let source = include_str!("identity.rs");
        let replace_body = source
            .split("fn replace_default_key(")
            .nth(1)
            .and_then(|tail| tail.split("\npub fn ").next())
            .expect("replace_default_key should be present");
        assert!(
            replace_body.contains("arm_pem_retirement")
                && replace_body.contains("arm_key_retire_todo")
                && replace_body.contains("commit_registry_locked"),
            "the explicit identity replacement must arm the pem evidence and the old-key todo, and commit both with the registry:\n{replace_body}"
        );
        let remove_body = source
            .split("pub fn apply_key_remove(")
            .nth(1)
            .and_then(|tail| tail.split("\n/// ").next())
            .expect("apply_key_remove should be present");
        assert!(
            remove_body.contains("arm_pem_retirement")
                && remove_body.contains("arm_key_retire_todo")
                && remove_body.contains("commit_registry_locked"),
            "an explicit key removal must arm a matching pem's evidence and the old-key todo too:\n{remove_body}"
        );
    }

    // ─── codex r3-m P1：rename 已生效后，目录持久化失败不得毁掉新密钥 ──────────

    /// 目录 fsync 失败（rename 已把注册表换入）：生成必须成功返回，登记项、
    /// key 文件、protected 记账全部在位——注册流程只允许在「注册表尚未替换」
    /// 时清理 key 文件。
    #[test]
    fn generate_keeps_the_new_key_when_the_registry_is_replaced_but_unsynced() {
        let (dir, pem, _k1) = migrated_root();
        let plan = plan_key_generate(dir.path(), &pem, Some("g"), &protect(Some("gp"), false))
            .expect("generate plan");
        ks::fault_dir_sync_for_test(&ks::registry_path(dir.path()));
        let generated = apply_key_generate(dir.path(), &pem, &plan);
        // codex r3-n P2（测试可靠性）：按自己的注册表路径清——全局清空会
        // 掉别的并行用例刚注入、尚未消费的故障。
        ks::fault_clear_path_for_test(&ks::registry_path(dir.path()));
        let new_id = generated
            .expect("the rename already landed — a dir-fsync hiccup must not fail the generate");
        // 状态断言：登记项、key 文件、protected 记账都在。
        let store = ks::read_store(dir.path()).unwrap();
        assert!(
            store.keys.iter().any(|k| k.key_id == new_id),
            "the new key must stay registered:\n{store:?}"
        );
        assert!(ks::key_file_path(dir.path(), &new_id).exists());
        assert_eq!(
            ks::read_protected_markers(dir.path()).unwrap().get(&new_id),
            Some(&true)
        );
    }

    /// 目录 open 失败（应用根可写可遍历但不可读，密钥子目录权限正常）——
    /// 同上一条：rename 已生效，生成成功、状态完整。导入路径同验。
    #[cfg(unix)]
    #[test]
    fn generate_and_import_keep_the_new_key_when_only_the_dir_open_fails() {
        use std::os::unix::fs::PermissionsExt as _;

        // ── 生成路径 ──
        let (dir, pem, _k1) = migrated_root();
        let plan = plan_key_generate(dir.path(), &pem, Some("g"), &protect(None, true))
            .expect("generate plan");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let generated = apply_key_generate(dir.path(), &pem, &plan);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let new_id = generated
            .expect("the rename already landed — a dir-open failure must not fail the generate");
        let store = ks::read_store(dir.path()).unwrap();
        assert!(store.keys.iter().any(|k| k.key_id == new_id));
        assert!(ks::key_file_path(dir.path(), &new_id).exists());

        // ── 导入路径（多钥世界：导入替换显式默认 k2，k1 保留）──
        let (dir2, pem2, k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir2.path(), &pem2).unwrap();
        std::fs::set_permissions(dir2.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome =
            apply_import_replace(dir2.path(), &pem2, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir2.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let new_import_id = ks::key_id_of(&imported);
        let outcome = outcome
            .expect("the rename already landed — a dir-open failure must not fail the import");
        assert!(matches!(
            outcome,
            ImportReplaceOutcome::ReplacedDefault { ref new_key_id, .. }
                if new_key_id == &new_import_id
        ));
        let after = ks::read_store(dir2.path()).unwrap();
        assert_eq!(after.keys.len(), 2, "k1 (non-default) stays, k2 replaced");
        assert!(after.keys.iter().any(|k| k.key_id == ks::key_id_of(&k1)));
        assert!(!after.keys.iter().any(|k| k.key_id == k2_id));
        assert!(ks::key_file_path(dir2.path(), &new_import_id).exists());
        assert!(ks::key_file_path(dir2.path(), &ks::key_id_of(&k1)).exists());
        // codex r3-n P1: the directory sync is UNCONFIRMED — the old default
        // key file stays (the registry might roll back to a snapshot that
        // still references it); the deletion is deferred via the todo.
        assert!(ks::key_file_path(dir2.path(), &k2_id).exists());
        assert!(todo_has(dir2.path(), &k2_id), "the deferred cleanup must be in the registry");
        // 权限恢复后补做：待办执行，旧 key 文件被清。
        ks::process_retire_todo(dir2.path());
        assert!(!ks::key_file_path(dir2.path(), &k2_id).exists());
        assert!(todo_is_empty(dir2.path()));
    }

    /// 注册表「尚未替换」时（应用根不可写，tmp 都建不出来）清理仍然发生：
    /// 申请失败、注册表不含新钥、刚写的 key 文件被回收。
    #[cfg(unix)]
    #[test]
    fn generate_cleans_the_key_only_when_the_registry_was_not_replaced() {
        use std::os::unix::fs::PermissionsExt as _;

        let (dir, pem, _k1) = migrated_root();
        let plan = plan_key_generate(dir.path(), &pem, Some("g"), &protect(None, true))
            .expect("generate plan");
        let new_id = ks::key_id_of(&plan.identity);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let err = apply_key_generate(dir.path(), &pem, &plan).unwrap_err();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("tmp key write failed"), "{err}");
        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(
            store.keys.len(),
            1,
            "the registry was never replaced — no new registration:\n{store:?}"
        );
        assert!(
            !ks::key_file_path(dir.path(), &new_id).exists(),
            "a refused transaction must not litter the key file"
        );
    }

    // ─── codex r4 P2：失败提交不带退役证据（证据与注册表同一原子提交）─────────
    //
    // 旧机制「标记写失败先于注册表变异中止」的三条测试随证据入库而改写：
    // arm 现在是内存操作（不会单独失败），证据与注册表同一次原子写——失败
    // 注入只能落在注册表写入上。断言升级为「失败提交不带证据」：磁盘上的
    // 注册表 JSON 里不得出现 identity_pem_retired 字段（codex r4 发现 5 的
    // 根：失败提交若留下证据，一次更高版本的备份恢复就能让扫描删 PEM）。

    fn assert_registry_json_has_no_retirement_evidence(registry: &Path) {
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(registry).unwrap()).unwrap();
        assert!(
            cfg.get("identity_pem_retired").is_none(),
            "a failed commit must not leave retirement evidence in the registry: {cfg}"
        );
    }

    /// 注册表提交失败的 reset：整个操作失败、世界原样、无证据、pem 在。
    #[test]
    fn a_failed_reset_commit_leaves_no_retirement_evidence() {
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        let plan = plan_reset_identity(dir.path(), &pem).unwrap();
        ks::fault_tmp_open_for_test(&ks::registry_path(dir.path()));
        let err = apply_reset_identity(dir.path(), &pem, &plan, &fresh_slots());
        ks::fault_clear_path_for_test(&ks::registry_path(dir.path()));
        let err = err.unwrap_err();
        assert!(err.contains("tmp key write failed"), "{err}");
        // 注册表未提交：旧 key 仍是唯一登记项、无证据、pem 原样。
        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(store.keys[0].key_id, k1_id);
        assert_registry_json_has_no_retirement_evidence(&ks::registry_path(dir.path()));
        assert!(pem.exists());
    }

    /// 注册表提交失败的导入替换（pem 持有被替换的默认 key）：同上。
    #[test]
    fn a_failed_import_replace_commit_leaves_no_retirement_evidence() {
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        ks::fault_tmp_open_for_test(&ks::registry_path(dir.path()));
        let err =
            apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        ks::fault_clear_path_for_test(&ks::registry_path(dir.path()));
        let err = err.unwrap_err();
        assert!(err.contains("tmp key write failed"), "{err}");
        let store = ks::read_store(dir.path()).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(store.keys[0].key_id, k1_id);
        assert_registry_json_has_no_retirement_evidence(&ks::registry_path(dir.path()));
        assert!(pem.exists());
    }

    /// 注册表提交失败的显式删除（pem 恰持有被删 key）：同上。
    #[test]
    fn a_failed_key_remove_commit_leaves_no_retirement_evidence() {
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let k1_id = ks::key_id_of(&k1);
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_key_remove(&store, &k1_id).unwrap();
        ks::fault_tmp_open_for_test(&ks::registry_path(dir.path()));
        let err = apply_key_remove(dir.path(), &pem, &plan, &fresh_slots());
        ks::fault_clear_path_for_test(&ks::registry_path(dir.path()));
        let err = err.unwrap_err();
        assert!(err.contains("tmp key write failed"), "{err}");
        let after = ks::read_store(dir.path()).unwrap();
        assert!(after.keys.iter().any(|k| k.key_id == k1_id));
        assert!(ks::key_file_path(dir.path(), &k1_id).exists());
        assert_registry_json_has_no_retirement_evidence(&ks::registry_path(dir.path()));
    }

    // ─── codex r3-n P1：目录同步未确认时不清旧 key 文件 ────────────────────────
    //
    // 持续失败用 chmod 0300（可写可遍历、不可打开目录句柄）与 codex 的独立
    // 实验同形态：write_private_atomic 的 rename 后目录 open 失败 → 未确认，
    // finalize 的补同步也失败 → 旧 key 文件保留 + 待办。

    /// 替换的注册表目录同步未确认：替换返回成功、注册表是新内容，但旧默认
    /// key 文件仍在、待办已记；权限恢复后补做（启动/确认写入）把旧 key 清掉。
    #[cfg(unix)]
    #[test]
    fn replacement_dir_sync_unconfirmed_keeps_the_old_key_and_schedules_cleanup() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(
                outcome,
                Ok(ImportReplaceOutcome::ReplacedDefault { .. })
            ),
            "the rename landed — an unconfirmed dir sync must not fail the replace: {outcome:?}"
        );
        // 注册表是新内容。
        let store = ks::read_store(dir.path()).unwrap();
        assert!(!store.keys.iter().any(|k| k.key_id == k2_id));
        assert!(store.keys.iter().any(|k| k.key_id == ks::key_id_of(&imported)));
        // 旧默认 key 文件仍在 + 待办已记（注册表表字段）。
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
        assert!(todo_has(dir.path(), &k2_id), "the deferred cleanup must name the old key");
        // 补做（下一次启动/确认写入）：旧 key 文件被清、待办收口。
        ks::process_retire_todo(dir.path());
        assert!(!ks::key_file_path(dir.path(), &k2_id).exists());
        assert!(todo_is_empty(dir.path()));
    }

    /// 显式删除的注册表目录同步未确认：删除返回成功、注册表不含该 key，但
    /// key 文件仍在、待办已记；补做后清掉。
    #[cfg(unix)]
    #[test]
    fn key_remove_dir_sync_unconfirmed_keeps_the_old_key_and_schedules_cleanup() {
        use std::os::unix::fs::PermissionsExt as _;
        // two_key_default_second 里 k2 是显式默认（register_second_key）——
        // 删非默认的 k1。
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let removed_id = ks::key_id_of(&k1);
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_key_remove(dir.path(), &pem, &plan, &fresh_slots());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok(), "the rename landed: {outcome:?}");
        let after = ks::read_store(dir.path()).unwrap();
        assert!(!after.keys.iter().any(|k| k.key_id == removed_id));
        assert!(ks::key_file_path(dir.path(), &removed_id).exists());
        assert!(todo_has(dir.path(), &removed_id));
        ks::process_retire_todo(dir.path());
        assert!(!ks::key_file_path(dir.path(), &removed_id).exists());
        assert!(todo_is_empty(dir.path()));
    }

    /// codex r5 必修 6(a)：显式删除没有绕过确认的立即路径——即使删的是未
    /// 绑定的非默认钥，只要注册表里**另一把**登记钥的文件缺失，全套确认
    /// 就不成立：旧 key 文件不删、待办留在表里。旧实现把显式删除的密钥
    /// 目录当成已确认，会当场 unlink（随后 PEM 扫描才保留，codex r5 发现 6）。
    #[cfg(unix)]
    #[test]
    fn an_explicit_remove_defers_the_old_key_when_another_registered_file_is_missing() {
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let removed_id = ks::key_id_of(&k1);
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        // 另一把（默认）登记钥的文件缺失——确认条件「每个登记 key 文件存在
        // 且可读」不成立。
        std::fs::remove_file(ks::key_file_path(dir.path(), &k2_id)).unwrap();
        apply_key_remove(dir.path(), &pem, &plan, &fresh_slots()).unwrap();
        let after = ks::read_store(dir.path()).unwrap();
        assert!(!after.keys.iter().any(|k| k.key_id == removed_id));
        assert!(
            ks::key_file_path(dir.path(), &removed_id).exists(),
            "the unconfirmed removal must not delete the old key file"
        );
        assert!(
            todo_has(dir.path(), &removed_id),
            "the todo stays for the next confirmed pass"
        );
        assert!(pem.exists());
    }

    /// codex r6 P2（发现 2）：显式删除时旧文件实例读不到（keys 目录 0600，
    /// stat 返回 PermissionDenied）。修复前 `.ok()?` 把它变成 None：操作
    /// 报成功、旧私钥留盘且没有待办。现在在退役提交前 Err；恢复权限后
    /// 重试成功，旧私钥由待办清掉。
    #[cfg(unix)]
    #[test]
    fn an_unreadable_old_file_instance_fails_the_removal_before_commit() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let root = dir.path();
        let removed_id = ks::key_id_of(&k1);
        let key_file = ks::key_file_path(root, &removed_id);
        let plan = plan_key_remove(&ks::read_store(root).unwrap(), &removed_id).unwrap();
        let before_registry = std::fs::read(ks::registry_path(root)).unwrap();
        std::fs::set_permissions(ks::keys_dir(root), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        let err = apply_key_remove(root, &pem, &plan, &fresh_slots()).unwrap_err();
        std::fs::set_permissions(ks::keys_dir(root), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(err.contains("instance"), "the stat error must reach the caller: {err}");
        // 没有提交：登记项、旧私钥、注册表原始字节、PEM 全在，且没有待办。
        assert!(
            ks::read_store(root)
                .unwrap()
                .keys
                .iter()
                .any(|k| k.key_id == removed_id),
            "the removal must not be committed"
        );
        assert!(key_file.exists(), "the old private key stays on disk");
        assert_eq!(
            std::fs::read(ks::registry_path(root)).unwrap(),
            before_registry,
            "no registry write happened"
        );
        assert!(todo_is_empty(root), "no todo was armed behind the failure");
        assert!(pem.exists());
        // 恢复权限后重试：成功，旧私钥由表待办清掉。
        apply_key_remove(root, &pem, &plan, &fresh_slots()).unwrap();
        assert!(!key_file.exists(), "the retried removal cleans the old key file");
        assert!(todo_is_empty(root));
        assert!(pem.exists(), "the pem is only retired by a scan");
    }

    /// codex 的快照恢复实验：同步未确认后把注册表恢复成替换前的内容——
    /// 旧 key 仍被引用，待办不得删它，启动检查不报「登记缺 key 文件」。
    #[cfg(unix)]
    #[test]
    fn snapshot_restore_after_unconfirmed_replacement_is_survivable() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        let registry = ks::registry_path(dir.path());
        // 替换前快照。
        let snapshot = std::fs::read(&registry).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        assert!(outcome.is_ok());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
        // 恢复替换前的注册表内容。
        std::fs::write(&registry, &snapshot).unwrap();
        // 待办补做：old 仍被引用 → 不删；启动检查（读注册表 + 校验）正常，
        // 不出现「registered key has no key file」。
        ks::process_retire_todo(dir.path());
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
        let store = ks::read_store(dir.path()).unwrap();
        registry::validate_invariants(&store).unwrap();
        assert!(store.keys.iter().any(|k| k.key_id == k2_id));
        assert!(ks::key_file_path(dir.path(), &ks::key_id_of(&k1)).exists());
    }

    /// 新 key 文件自己所在目录的同步未确认（keys 目录 0300）：同理不清理
    /// 旧默认 key。
    #[cfg(unix)]
    #[test]
    fn new_key_dir_sync_unconfirmed_keeps_the_old_key() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        let keys = ks::keys_dir(dir.path());
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            outcome,
            Ok(ImportReplaceOutcome::ReplacedDefault { .. })
        ));
        // 注册表已是新内容，但新 key 所在目录未确认 → 旧 key 文件保留。
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
        assert!(todo_has(dir.path(), &k2_id));
        ks::process_retire_todo(dir.path());
        assert!(!ks::key_file_path(dir.path(), &k2_id).exists());
        assert!(todo_is_empty(dir.path()));
    }

    // ─── codex r4 P1：启动/解锁入口的清理前置确认（修复 1、修复 2）────────────
    //
    // 产品入口 = lib.rs 启动闭包的完整序列（待办补做 → 迁移检查 → PEM 扫描，
    // 只在 AlreadyMigrated 时扫描）与 lib.rs 解锁命令的扫描（带口令）。
    // 测试直接重现这两个序列，不直接调补做函数。

    /// lib.rs 启动闭包的完整序列。Err/非 AlreadyMigrated 的迁移不触发扫描
    /// （与 lib.rs 的 match 分支一致）。
    fn boot_sequence(
        root: &Path,
        pem: &Path,
    ) -> (
        std::result::Result<ks::MigrationOutcome, String>,
        Option<std::result::Result<ks::RetirementOutcome, String>>,
    ) {
        ks::process_retire_todo(root);
        let migration = ks::migrate_legacy_identity_pem(root, pem);
        match migration {
            Ok(ks::MigrationOutcome::AlreadyMigrated) => {
                let scan = ks::retire_legacy_identity_pem(root, pem);
                (migration, Some(scan))
            }
            _ => (migration, None),
        }
    }

    /// r3-p：待办住在注册表里（表字段 identity_key_retire_todo）——旧
    /// 断言「独立 identity_retire_todo 文件存在/内容」全部改到这里；独立
    /// 文件已退役（不写、不读、不按它删）。
    fn todo_has(root: &Path, key_id: &str) -> bool {
        ks::read_key_retire_todo(root).unwrap().contains_key(key_id)
    }
    fn todo_is_empty(root: &Path) -> bool {
        ks::read_key_retire_todo(root).unwrap().is_empty()
    }

    /// codex r4 P1 场景「新表在而新钥缺失」（codex 实验的复刻）：替换时目录
    /// 同步失败 → 新注册表、旧 key 文件与待办都在；恢复时模拟新 key 的目录
    /// 项丢失（文件不在）。启动补做必须在同一把写锁内发现「新注册表登记的
    /// key 文件缺失」，保留旧 key 与待办、迁移随后报 corrupt——不能先删掉
    /// 用来救回旧身份的最后一份旧默认钥。
    #[cfg(unix)]
    #[test]
    fn boot_todo_cleanup_requires_every_registered_key_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome =
            apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok(), "the rename landed: {outcome:?}");
        let new_id = ks::key_id_of(&imported);
        // 新 key 的目录项丢失（掉电窗口的模拟）。
        std::fs::remove_file(ks::key_file_path(dir.path(), &new_id)).unwrap();

        let (migration, scan) = boot_sequence(dir.path(), &pem);
        // 迁移检查随后报 corrupt（新钥缺失），扫描不跑。
        assert!(
            matches!(&migration, Err(e) if e.contains("has no key file")),
            "the migration must refuse the world with a missing new key: {migration:?}"
        );
        assert!(scan.is_none());

        // 灾难没有发生：旧默认 key 文件、待办、PEM（k1 的回滚锚）全部保留。
        assert!(
            ks::key_file_path(dir.path(), &k2_id).exists(),
            "the old default key file must survive the boot check"
        );
        assert!(todo_has(dir.path(), &k2_id));
        assert!(ks::key_file_path(dir.path(), &ks::key_id_of(&k1)).exists());
        assert!(pem.exists());
    }

    /// codex r4 P1 场景「注册表缺失」：仅缺注册表时读成空表、结构校验照样
    /// 通过——补做不得因此在空表上删掉旧默认钥。
    #[cfg(unix)]
    #[test]
    fn boot_todo_cleanup_requires_the_registry_file_itself() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome =
            apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok());
        // 这次只丢注册表（目录项丢失）。
        std::fs::remove_file(ks::registry_path(dir.path())).unwrap();

        let (migration, scan) = boot_sequence(dir.path(), &pem);
        // 迁移走 pem 分支（重新登记 k1，单钥兼容态），扫描不跑。
        assert!(
            matches!(&migration, Ok(ks::MigrationOutcome::Migrated { .. })),
            "{migration:?}"
        );
        assert!(scan.is_none());
        // 旧默认 key 文件没有被空表世界吃掉。r3-p：待办与注册表同存亡——
        // 注册表丢了，授权它删除的待办跟着消失；重建的表不带任何待办。
        assert!(
            ks::key_file_path(dir.path(), &k2_id).exists(),
            "a missing registry must not authorize the old-key deletion"
        );
        assert!(
            todo_is_empty(dir.path()),
            "the rebuilt registry carries no retire todo"
        );
        assert!(pem.exists());
    }

    /// codex r4 P1 场景「旧表恢复」（回归保护，r3-n 已关）：同步未确认后把
    /// 注册表恢复成替换前内容——旧 key 仍被引用，待办不得删它，启动检查
    /// 正常。
    #[cfg(unix)]
    #[test]
    fn boot_todo_cleanup_survives_an_old_table_restore() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        let registry = ks::registry_path(dir.path());
        let snapshot = std::fs::read(&registry).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome =
            apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok());
        std::fs::write(&registry, &snapshot).unwrap();

        let (migration, scan) = boot_sequence(dir.path(), &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(matches!(scan, Some(Ok(ks::RetirementOutcome::Kept(_)))), "{scan:?}");
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
        // r3-p：待办与注册表同存亡——恢复旧表即撤销删除授权（表待办随
        // 替换的注册表一起被覆盖回滚）。
        assert!(
            todo_is_empty(dir.path()),
            "the restore voids the todo: authorization travels with the table"
        );
        assert!(pem.exists());
    }

    /// codex r6 P2（发现 3）产品入口：一条合法可消费的待办旁放一条规范
    /// ID、已知操作、`mtime_nanos = 1e9` 的待办——修复前解析通过、整轮
    /// 继续：合法条目的旧文件被删、PEM 也被扫描删掉。现在实例字段的可
    /// 表示范围与符号一致性在解析时校验，整表 corrupt：什么也不删。
    #[cfg(unix)]
    #[test]
    fn an_out_of_range_file_instance_stops_the_whole_cleanup_round() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let root = dir.path();
        let removed_id = ks::key_id_of(&k1);
        let removed_file = ks::key_file_path(root, &removed_id);
        // 合法待办：显式删除 k1，目录同步保持失败 → 旧文件与待办都留下。
        let plan = plan_key_remove(&ks::read_store(root).unwrap(), &removed_id).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o300)).unwrap();
        apply_key_remove(root, &pem, &plan, &fresh_slots()).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(removed_file.exists() && todo_has(root, &removed_id));
        // 再放一条写入端不可能产生的坏实例行（规范 ID + 已知操作）。
        let bogus = ks::key_id_of(&Identity::generate());
        let registry = ks::registry_path(root);
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        cfg["identity_key_retire_todo"][bogus.as_str()] = serde_json::json!({
            "op": "remove",
            "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 1_000_000_000 }
        });
        std::fs::write(&registry, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let raw = std::fs::read(&registry).unwrap();

        let (migration, scan) = boot_sequence(root, &pem);
        assert!(
            matches!(&migration, Err(e) if e.contains("mtime_nanos")),
            "the out-of-range instance must make the table corrupt: {migration:?}"
        );
        assert!(scan.is_none());
        assert!(removed_file.exists(), "the valid entry's old file is not consumed");
        assert_eq!(std::fs::read(&registry).unwrap(), raw, "the registry bytes are unchanged");
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        assert!(
            after["identity_key_retire_todo"][removed_id.as_str()].is_object(),
            "the valid todo entry stays in the table"
        );
        assert!(pem.exists(), "the pem stays while the table is corrupt");
    }

    // ─── codex r5 P1/P2：待办入注册表 + 文件实例绑定（r3-p 机制）────────────

    /// codex r5 合并前发现 1 的复刻（必修 1），这次用**真实的原始快照字节**
    /// （保存 → 操作 → 原样恢复）：显式删除非默认钥 A（目录同步未确认，
    /// 表待办已随提交落盘）→ 保存注册表原始字节 → 正式入口重新导入同一把
    /// A（重新登记在注入层撤销记账与待办）→ 只恢复旧快照字节（不动任何
    /// key 文件）→ 启动：恢复回来的旧待办绑的是旧文件实例，盘上是重新
    /// 导入写出的新实例——对不上，不得删 A.key；记账见 key 文件在
    /// （NotFound 不成立），不得删 PEM。五样：A.key、PEM、待办（作废）、
    /// 迁移结果、新导入的钥。
    #[cfg(unix)]
    #[test]
    fn a_real_snapshot_rollback_after_reimport_keeps_the_reimported_key() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let root = dir.path();
        let removed_id = ks::key_id_of(&k1);
        let key_file = ks::key_file_path(root, &removed_id);
        let store = ks::read_store(root).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o300)).unwrap();
        apply_key_remove(root, &pem, &plan, &fresh_slots()).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(key_file.exists(), "the unconfirmed removal defers the file deletion");
        // 真实原始快照：此刻盘上的注册表字节（含记账与待办）。
        let before = std::fs::read(ks::registry_path(root)).unwrap();
        assert!(todo_has(root, &removed_id));
        assert_eq!(
            ks::read_pem_retired_ops(root).unwrap().get(&removed_id),
            Some(&"remove".to_string())
        );
        // 正式入口重新导入同一把钥：重新登记 → 注入层撤销记账与待办
        // （与授权那次退役同一个提交）。
        let plan = plan_key_import(
            root,
            &pem,
            &k1.to_pkcs8_pem().unwrap(),
            Some("readded"),
            None,
            None,
        )
        .unwrap();
        let imported_id = apply_key_import(root, &pem, &plan).unwrap();
        assert_eq!(imported_id, removed_id, "the same material maps back to the same keyId");
        assert!(todo_is_empty(root), "the re-registration voids the todo in that commit");
        assert!(
            ks::read_pem_retired_ops(root).unwrap().is_empty(),
            "the re-registration voids the retirement evidence too"
        );
        assert!(key_file.exists(), "the reimport rewrote the key file");
        // 只恢复刚保存的注册表字节（没动任何 key 文件）。
        std::fs::write(ks::registry_path(root), &before).unwrap();
        assert!(todo_has(root, &removed_id), "the restored snapshot carries the old todo");

        let (migration, scan) = boot_sequence(root, &pem);
        // ① 迁移照常（表完整有效）。② PEM 在：扫描见 key 文件在
        // （NotFound 不成立）。③ ④ 旧 key 文件（A.key）在：待办的实例
        // 比对对不上重新导入写出的新文件——不删、条目作废。
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(
            matches!(scan, Some(Ok(ks::RetirementOutcome::Kept(_)))),
            "the scan must not fire while the reimported key file exists: {scan:?}"
        );
        assert!(
            key_file.exists(),
            "the stale todo names the OLD file instance — it must not delete the reimported key"
        );
        assert!(
            todo_is_empty(root),
            "the mismatching todo entry is voided (removed) during the boot cleanup"
        );
        assert!(pem.exists());
        // ⑤ 对照组的另一把钥不受牵连（直接读指定路径，不用目录项数推断）。
        assert!(
            ks::key_file_path(root, &k2_id).exists(),
            "the other registered key file is untouched"
        );
    }

    /// codex r5 合并前发现 2 的复刻（必修 2a）：丢失注册表后**两个代次**
    /// 的启动（不同 process instance，等价两个 OS 进程；r6 评审指出旧用例
    /// 用同一进程的两次函数调用冒充两次启动）。
    /// 第 1 代：补做读不到表（注册表缺失 = 无任何待办与记账），迁移从 PEM
    /// 重建单钥表；第 2 代：重建表完整有效、目录可同步——没有任何待办，
    /// 旧默认 `.key` 与替换钥都继续活着；PEM 则按**普通退役窗口**在继承
    /// 到 pending 的第二代被清（r6 两个 PID 的实测行为，不是「什么都不
    /// 删」）。此后恢复原始表、再恢复含待办的授权快照，旧默认钥只在后者
    /// 被清。
    #[cfg(unix)]
    #[test]
    fn missing_registry_boots_rebuild_a_todo_free_table_and_keep_the_old_key() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let root = dir.path();
        let old_key = ks::key_file_path(root, &k2_id);
        let migrated_key = ks::key_file_path(root, &ks::key_id_of(&k1));
        let original = std::fs::read(ks::registry_path(root)).unwrap();
        let imported = Identity::generate();
        let replacement_key = ks::key_file_path(root, &ks::key_id_of(&imported));
        let expectation = ImportExpectation::current(root, &pem).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(root, &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(old_key.exists(), "the unconfirmed replace defers the old-key deletion");
        assert!(replacement_key.exists(), "the actual replacement key is on disk");
        assert!(todo_has(root, &k2_id));
        let authorized_table = std::fs::read(ks::registry_path(root)).unwrap();
        // 丢注册表（目录项丢失）。
        std::fs::remove_file(ks::registry_path(root)).unwrap();

        // 第 1 代：迁移重建（pending 由这一代布置）。
        ks::set_process_instance_for_test(Some("11111111111111111111111111111111"));
        let (migration, scan) = boot_sequence(root, &pem);
        assert!(
            matches!(migration, Ok(ks::MigrationOutcome::Migrated { .. })),
            "boot 1: {migration:?}"
        );
        assert!(scan.is_none(), "boot 1: no scan right after a migration");
        assert!(old_key.exists(), "boot 1: the rescue key survives");
        assert!(replacement_key.exists(), "boot 1: the actual replacement key survives");
        assert!(migrated_key.exists(), "boot 1: the rebuilt key file exists");
        assert!(pem.exists(), "boot 1: the migration session keeps the pem");
        assert!(todo_is_empty(root), "boot 1: the rebuilt table has no todos");

        // 第 2 代：继承 pending → 普通退役窗口打开。重建表登记 k1（= pem），
        // 明文 key 文件与 PEM 逐字节同钥、目录同步已确认——PEM 按普通退役
        // 被删（r6 两个 PID 的实测）。旧默认 .key 与替换钥不在任何待办里，
        // 继续活着。
        ks::set_process_instance_for_test(Some("22222222222222222222222222222222"));
        let (migration, scan) = boot_sequence(root, &pem);
        assert!(
            matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)),
            "boot 2: {migration:?}"
        );
        assert!(
            matches!(scan, Some(Ok(ks::RetirementOutcome::Removed))),
            "boot 2: the inherited pending marker opens the ordinary retirement window: {scan:?}"
        );
        assert!(!pem.exists(), "boot 2: the pem is retired by the ordinary window");
        assert!(old_key.exists(), "boot 2: the old default `.key` survives (no todo authorizes it)");
        assert!(replacement_key.exists(), "boot 2: the replacement key survives");
        assert!(migrated_key.exists(), "boot 2");
        assert!(todo_is_empty(root), "boot 2: the rebuilt table has no todos");

        // 恢复原始表（替换前，含 k1 + 旧默认 k2）：启动照常；PEM 已不在。
        std::fs::write(ks::registry_path(root), &original).unwrap();
        let (migration, scan) = boot_sequence(root, &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(matches!(scan, Some(Ok(ks::RetirementOutcome::NoLegacyFile))), "{scan:?}");
        assert!(old_key.exists() && replacement_key.exists());

        // 再恢复「含待办授权的替换后快照」：待办绑定的旧实例仍在盘上、
        // 注册表有效、目录同步已确认——这一次旧默认 `.key` 被清。
        std::fs::write(ks::registry_path(root), &authorized_table).unwrap();
        let (migration, scan) = boot_sequence(root, &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(matches!(scan, Some(Ok(ks::RetirementOutcome::NoLegacyFile))), "{scan:?}");
        assert!(!old_key.exists(), "the restored authorized snapshot cleans its old key");
        assert!(replacement_key.exists(), "the replacement key is not named by the todo");
        ks::set_process_instance_for_test(None);
    }

    /// codex r5 合并前发现 2 的单次启动反例（必修 2b）：移动壳的加性字段
    /// （退役记账）损坏时，启动的**第一件事**是整份注册表完整校验——
    /// corrupt 先露头，五样全部原样（旧钥、新钥、PEM、待办、报错本身）；
    /// 不得先消费待办再发现表坏。
    #[cfg(unix)]
    #[test]
    fn a_corrupt_retirement_field_reports_corrupt_and_keeps_everything() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let root = dir.path();
        let old_key = ks::key_file_path(root, &k2_id);
        // r6 评审：这里原来取的是迁移的 k1（`key_id_of(&k1)`），不是随后
        // 实际替换出来的钥；损坏记账用例同病。
        let migrated_key = ks::key_file_path(root, &ks::key_id_of(&k1));
        let imported = Identity::generate();
        let new_key = ks::key_file_path(root, &ks::key_id_of(&imported));
        let expectation = ImportExpectation::current(root, &pem).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(root, &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(old_key.exists() && todo_has(root, &k2_id));
        // 让记账字段损坏（keyId 不是规范 keyId）。
        let registry = ks::registry_path(root);
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        cfg["identity_pem_retired"] = serde_json::json!({"bad": "remove"});
        std::fs::write(&registry, serde_json::to_vec(&cfg).unwrap()).unwrap();

        let (migration, scan) = boot_sequence(root, &pem);
        // 补做读记账 → corrupt → 停手（什么都没删）；迁移检查随后报同一
        // 张表 corrupt；扫描不跑。
        assert!(
            matches!(&migration, Err(e) if e.contains("corrupt")),
            "the corrupt field must fail the boot check: {migration:?}"
        );
        assert!(scan.is_none());
        // 五样全在。
        assert!(old_key.exists(), "the corrupt field must not authorize the old-key deletion");
        assert!(new_key.exists(), "the actual replacement key (not the migrated k1)");
        assert!(migrated_key.exists());
        assert!(pem.exists());
        assert!(todo_has(root, &k2_id), "the todo stays untouched while the table is corrupt");
    }

    /// codex r4 P1/P2 场景「同步持续失败」（修复 2）：PEM 对应被显式删除的
    /// 钥——删除提交成功（记账随注册表落盘、旧 key 文件已清），此后目录
    /// 同步一直无法确认。启动与解锁两个入口的 PEM 扫描都必须保留 PEM；故障
    /// 消失后的下一次确认再清。
    #[cfg(unix)]
    #[test]
    fn a_dir_sync_that_never_confirms_keeps_the_pem_at_boot_and_unlock() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let removed_id = ks::key_id_of(&k1);
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        // 正常权限：删除提交成功——记账落盘、旧 key 文件当场清掉（PEM 留给
        // 扫描）。
        apply_key_remove(dir.path(), &pem, &plan, &fresh_slots()).unwrap();
        assert!(!ks::key_file_path(dir.path(), &removed_id).exists());
        assert_eq!(
            ks::read_pem_retired_ops(dir.path()).unwrap().get(&removed_id),
            Some(&"remove".to_string()),
            "the committed removal carries the retirement evidence"
        );
        assert!(pem.exists(), "the pem is only retired by a scan");
        // 此后目录同步一直无法确认（真实权限，与 codex 的实验同形态）。
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();

        // 启动入口。
        let (migration, scan) = boot_sequence(dir.path(), &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(
            matches!(
                &scan,
                Some(Ok(ks::RetirementOutcome::Kept(why)))
                    if why.contains("unconfirmed")
            ),
            "the boot scan must not fire while the sync is unconfirmed: {scan:?}"
        );
        assert!(pem.exists(), "the boot scan kept the pem");
        // 解锁入口（同一扫描器的带口令形态）。
        let unlock_scan =
            ks::retire_legacy_identity_pem_unlocked(dir.path(), &pem, "irrelevant");
        assert!(
            matches!(
                &unlock_scan,
                Ok(ks::RetirementOutcome::Kept(why)) if why.contains("unconfirmed")
            ),
            "the unlock scan must not fire while the sync is unconfirmed: {unlock_scan:?}"
        );
        assert!(pem.exists());

        // 故障消失后的下一次确认：记账授权 + 全套确认通过 → PEM 清掉。
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let (migration, scan) = boot_sequence(dir.path(), &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(matches!(scan, Some(Ok(ks::RetirementOutcome::Removed))), "{scan:?}");
        assert!(!pem.exists());
    }

    /// codex r4 P2（修复 2 的另一半）：同步持续失败期间，待办里的旧 key 与
    /// PEM 对应同一把钥——待办消费失败，扫描在 key 文件还在时不授权；故障
    /// 消失后一次启动把待办（key 文件）与 PEM 一起收口。
    #[cfg(unix)]
    #[test]
    fn a_dir_sync_that_never_confirms_defers_the_whole_pem_and_old_key_pair() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let removed_id = ks::key_id_of(&k1);
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_key_remove(dir.path(), &pem, &plan, &fresh_slots());
        assert!(outcome.is_ok(), "the rename landed: {outcome:?}");
        // 0300 保持：旧 key 文件 + 待办 + PEM 都留。
        assert!(ks::key_file_path(dir.path(), &removed_id).exists());
        assert!(todo_has(dir.path(), &removed_id));
        let (migration, scan) = boot_sequence(dir.path(), &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(matches!(scan, Some(Ok(ks::RetirementOutcome::Kept(_)))), "{scan:?}");
        assert!(pem.exists());
        assert!(ks::key_file_path(dir.path(), &removed_id).exists());
        assert!(todo_has(dir.path(), &removed_id));

        // 故障消失：一次启动把旧 key 文件（待办）与 PEM 一起清。
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let (migration, scan) = boot_sequence(dir.path(), &pem);
        assert!(matches!(migration, Ok(ks::MigrationOutcome::AlreadyMigrated)));
        assert!(matches!(scan, Some(Ok(ks::RetirementOutcome::Removed))), "{scan:?}");
        assert!(!ks::key_file_path(dir.path(), &removed_id).exists());
        assert!(todo_is_empty(dir.path()));
        assert!(!pem.exists());
    }

    /// codex r4 P2（修复 6）：删除未绑定、非默认的钥不推进 default_version
    /// / 设备计数——另一页面带旧快照（同 keyId、同版本）的操作照常解析，
    /// 不报 identity_binding_changed。r3-n 曾把显式删除整体 bump，令无关
    /// 页面的快照失效（identity.rs 旧注释自己记录过这个问题）。
    #[test]
    fn removing_an_unbound_non_default_key_keeps_other_pages_snapshots_valid() {
        // k2 显式默认、k1 非默认未绑定；页面快照 pin 的是 k2。
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let before = ks::read_store(dir.path()).unwrap();
        let before_version = before.default_version;
        let key_ref = crate::identity::KeyRefParams {
            global: false,
            scope: Some(SCOPE.to_string()),
            device_id: Some("dev-other-page".to_string()),
            key_id: Some(k2_id.clone()),
            binding_version: Some(before_version),
        };
        // 前置：旧快照在删除前可解析（产品入口 resolve_target_with）。
        resolve_target_with(&before, Some(&key_ref)).unwrap();

        let plan = plan_key_remove(&before, &ks::key_id_of(&k1)).unwrap();
        apply_key_remove(dir.path(), &pem, &plan, &fresh_slots()).unwrap();

        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(
            after.default_version, before_version,
            "an unbound non-default removal must not advance the version counters"
        );
        // 另一页面带旧快照的操作照常工作。
        resolve_target_with(&after, Some(&key_ref))
            .unwrap_or_else(|e| panic!("the old snapshot must stay valid: {e}"));
        assert_eq!(
            target_key_id(&resolve_target_with(&after, Some(&key_ref)).unwrap()),
            k2_id,
        );
    }

    /// codex r4 顺手项（修复 9，r3-p 机制）：立即清理的 unlink 失败不能被
    /// 吞——待办在提交前已入注册表，提交后的公共补做删不动时条目原样留
    /// 在表里，权限恢复后下一次补做收尾（消费幂等）。
    #[cfg(unix)]
    #[test]
    fn an_immediate_cleanup_unlink_failure_still_schedules_the_todo() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let removed_id = ks::key_id_of(&k1);
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        // 注册表目录可写（提交成功），密钥目录去掉写权限（unlink 失败）。
        std::fs::set_permissions(
            ks::keys_dir(dir.path()),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        let outcome = apply_key_remove(dir.path(), &pem, &plan, &fresh_slots());
        std::fs::set_permissions(
            ks::keys_dir(dir.path()),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert!(outcome.is_ok(), "the registry commit succeeded: {outcome:?}");
        assert!(
            ks::key_file_path(dir.path(), &removed_id).exists(),
            "the unlink failed — the file must stay"
        );
        assert!(
            todo_has(dir.path(), &removed_id),
            "the failed unlink must keep the todo entry (armed before the commit)"
        );
        // 权限恢复后补做收尾。
        ks::process_retire_todo(dir.path());
        assert!(!ks::key_file_path(dir.path(), &removed_id).exists());
        assert!(todo_is_empty(dir.path()));
    }

    /// codex r4 P2（修复 4）：「下一次确认写入后补做」接在确认写入路径上
    /// ——产品入口 = 备注更新（apply_key_set_comment）。同步未确认时留下
    /// 的旧 key 与待办，在恢复权限后、**不重启进程**的情况下随下一次确认
    /// 写入（备注更新）清掉。
    #[cfg(unix)]
    #[test]
    fn a_confirmed_comment_update_runs_the_retire_todo_in_process() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok());
        assert!(ks::key_file_path(dir.path(), &k2_id).exists());
        assert!(todo_has(dir.path(), &k2_id));

        // 同进程内的下一次确认写入：备注更新。写入本身成功 → 公共收口在
        // 同一临界区跑待办补做 → 旧 key 文件与待办一起清掉（probes.log:15
        // 的缺口）。
        let new_id = ks::key_id_of(&imported);
        let plan = KeyCommentPlan {
            key_id: new_id.clone(),
            comment: "renamed in-process".to_string(),
        };
        apply_key_set_comment(dir.path(), &plan).unwrap();
        assert!(
            !ks::key_file_path(dir.path(), &k2_id).exists(),
            "the next confirmed write must run the deferred cleanup"
        );
        assert!(todo_is_empty(dir.path()));
        // 备注本身也确实写进去了。
        let store = ks::read_store(dir.path()).unwrap();
        let entry = store.keys.iter().find(|k| k.key_id == new_id).unwrap();
        assert_eq!(entry.comment, "renamed in-process");
    }

    // ─── codex r5 P2（必修 4）：补做收口在每笔注册表事务的公共位置，
    // 备注以外的确认写入入口同样消费历史待办 ─────────────────────────────

    /// 布置：显式删除非默认钥 k1 且应用根 0300（提交成功、公共补做停手）
    /// → 权限恢复，表里留着一条待办。返回被删的 keyId。
    #[cfg(unix)]
    fn arrange_pending_todo(root: &Path, pem: &Path, k1: &Identity) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let removed_id = ks::key_id_of(k1);
        let store = ks::read_store(root).unwrap();
        let plan = plan_key_remove(&store, &removed_id).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o300)).unwrap();
        apply_key_remove(root, pem, &plan, &fresh_slots()).unwrap();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            ks::key_file_path(root, &removed_id).exists(),
            "arrange: the unconfirmed removal keeps the file"
        );
        assert!(todo_has(root, &removed_id), "arrange: the todo must be pending");
        removed_id
    }

    /// 对照入口 1/3：追加导入（apply_key_import）。历史待办在这次确认
    /// 写入的同一临界区被消费。
    #[cfg(unix)]
    #[test]
    fn an_append_import_consumes_the_pending_todo() {
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let removed_id = arrange_pending_todo(dir.path(), &pem, &k1);
        let third = Identity::generate();
        let plan = plan_key_import(
            dir.path(),
            &pem,
            &third.to_pkcs8_pem().unwrap(),
            Some("third"),
            None,
            None,
        )
        .unwrap();
        apply_key_import(dir.path(), &pem, &plan).unwrap();
        assert!(
            !ks::key_file_path(dir.path(), &removed_id).exists(),
            "the append import must run the deferred cleanup"
        );
        assert!(todo_is_empty(dir.path()));
        let store = ks::read_store(dir.path()).unwrap();
        assert!(store.keys.iter().any(|k| k.key_id == ks::key_id_of(&third)));
    }

    /// 对照入口 2/3：切换默认（apply_default_key_set）。
    #[cfg(unix)]
    #[test]
    fn a_default_switch_consumes_the_pending_todo() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(todo_has(dir.path(), &k2_id), "arrange: the replace left a todo");
        // 同进程内的下一次确认写入：切换默认（k1 仍在表里）。
        let store = ks::read_store(dir.path()).unwrap();
        let plan = plan_default_key_set(&store, Some(&ks::key_id_of(&k1))).unwrap();
        apply_default_key_set(dir.path(), &plan).unwrap();
        assert!(
            !ks::key_file_path(dir.path(), &k2_id).exists(),
            "the default switch must run the deferred cleanup"
        );
        assert!(todo_is_empty(dir.path()));
    }

    /// 对照入口 3/3：设置绑定（apply_binding_set）。
    #[cfg(unix)]
    #[test]
    fn a_binding_set_consumes_the_pending_todo() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();
        let imported = Identity::generate();
        let expectation = ImportExpectation::current(dir.path(), &pem).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let outcome = apply_import_replace(dir.path(), &pem, &imported, &fresh_slots(), &expectation);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(todo_has(dir.path(), &k2_id), "arrange: the replace left a todo");
        // 同进程内的下一次确认写入：把 dev-r5 绑到新的默认钥上。
        let store = ks::read_store(dir.path()).unwrap();
        let plan =
            plan_binding_set(&store, SCOPE, "dev-r5", &ks::key_id_of(&imported)).unwrap();
        apply_binding_set(dir.path(), &plan).unwrap();
        assert!(
            !ks::key_file_path(dir.path(), &k2_id).exists(),
            "the binding set must run the deferred cleanup"
        );
        assert!(todo_is_empty(dir.path()));
    }

    /// codex r6 P1（发现 1）反例①（启动入口）：合法退役记账 + 旧 key 文件
    /// 已清，只把**保护标记**字段的形状弄坏。修复前启动报 AlreadyMigrated、
    /// 随后扫描按显式记账删掉 PEM（显式分支不读保护标记）。现在启动的完整
    /// 校验从同一份注册表读出并解析共享结构与全部三个加性字段——坏字段先
    /// corrupt，扫描不跑，PEM 保留。
    #[cfg(unix)]
    #[test]
    fn a_corrupt_protected_field_blocks_the_explicit_pem_retirement_at_boot() {
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let root = dir.path();
        let removed_id = ks::key_id_of(&k1);
        let plan = plan_key_remove(&ks::read_store(root).unwrap(), &removed_id).unwrap();
        // 删除提交成功：记账随表落盘、旧 key 文件当场清掉（PEM 留给扫描）。
        apply_key_remove(root, &pem, &plan, &fresh_slots()).unwrap();
        assert!(!ks::key_file_path(root, &removed_id).exists());
        assert_eq!(
            ks::read_pem_retired_ops(root).unwrap().get(&removed_id),
            Some(&"remove".to_string()),
            "the explicit removal carries the retirement evidence"
        );
        assert!(pem.exists());
        // 只损坏保护标记字段的形状。
        let registry = ks::registry_path(root);
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        cfg["identity_key_protected"] = serde_json::json!(["invalid shape"]);
        std::fs::write(&registry, serde_json::to_vec(&cfg).unwrap()).unwrap();

        let (migration, scan) = boot_sequence(root, &pem);
        assert!(
            matches!(&migration, Err(e) if e.contains("identity_key_protected")),
            "the corrupt additive field must fail the boot check: {migration:?}"
        );
        assert!(scan.is_none(), "the scan never runs behind a corrupt registry");
        assert!(pem.exists(), "a corrupt field must never authorize the pem deletion");
    }

    /// codex r6 P1 反例②（成功解锁）：表待办字段含未知操作名时启动报
    /// corrupt；随后按 lib.rs 的真实顺序执行持锁解锁（明文钥、空口令）与
    /// 退役扫描。修复前解锁后的扫描读不到表待办（普通分支只读登记/标记），
    /// 保不成 PEM；现在扫描取同一份完整快照，坏字段 Err、PEM 保留。
    #[test]
    fn a_corrupt_todo_field_blocks_the_unlock_path_pem_retirement() {
        let (dir, pem, k1, _k2, _k2_id) = two_key_default_second();
        let root = dir.path();
        let live_id = ks::key_id_of(&k1);
        // pending = 上一进程布置：普通退役窗口已打开，PEM 的去留只由字段
        // 校验与同钥证明决定。
        std::fs::write(root.join("identity_pem_retire_pending"), b"1").unwrap();
        let registry = ks::registry_path(root);
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        cfg["identity_key_retire_todo"] = serde_json::json!({
            live_id.clone(): {
                "op": "later",
                "file": { "inode": 1, "len": 1, "mtime_secs": 0, "mtime_nanos": 0 }
            }
        });
        std::fs::write(&registry, serde_json::to_vec(&cfg).unwrap()).unwrap();

        let (migration, scan) = boot_sequence(root, &pem);
        assert!(
            matches!(&migration, Err(e) if e.contains("unrecognized operation name")),
            "the corrupt todo field must fail the boot check: {migration:?}"
        );
        assert!(scan.is_none());
        assert!(pem.exists());

        // lib.rs:2729–2745 的顺序：真实持锁解锁成功后交给退役扫描。
        let slots = fresh_slots();
        let unlocked = unlock_target_guarded(root, &pem, None, "", &slots);
        assert!(unlocked.is_ok(), "the unlock itself succeeds: {unlocked:?}");
        let after_unlock = ks::retire_legacy_identity_pem_unlocked(root, &pem, "");
        assert!(
            matches!(&after_unlock, Err(e) if e.contains("identity_key_retire_todo")),
            "the unlock scan must stop on the corrupt additive field: {after_unlock:?}"
        );
        assert!(
            pem.exists(),
            "a corrupt field must never authorize the pem deletion on the unlock path"
        );
    }

    /// omtn-p3m-r7 P2（唯一必修项）：保护标记的成员名不是产品 keyId 时，
    /// 即便值仍是合法布尔、其余字段与登记都正常，整份快照也必须是 corrupt：
    /// 启动、解锁后的扫描与删除前确认（确认门只接受通过完整校验的快照）
    /// 全部停手，PEM、登记与密钥文件原样保留。
    #[test]
    fn a_non_canonical_protected_marker_name_blocks_boot_unlock_and_the_delete_check() {
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let root = dir.path();
        let k1_id = ks::key_id_of(&k1);
        // 普通退役窗口已打开：没有坏字段时扫描会走到删除决策，坏字段必须先拦住。
        std::fs::write(root.join("identity_pem_retire_pending"), b"1").unwrap();
        let registry = ks::registry_path(root);
        let mut cfg: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        let mut bad_markers = serde_json::Map::new();
        bad_markers.insert("not-a-key-id".to_string(), serde_json::Value::Bool(true));
        cfg["identity_key_protected"] = serde_json::Value::Object(bad_markers);
        std::fs::write(&registry, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let corrupt_raw = std::fs::read(&registry).unwrap();

        // 启动：迁移检查报 corrupt，扫描不跑。
        let (migration, scan) = boot_sequence(root, &pem);
        assert!(
            matches!(&migration, Err(e) if e.contains("identity_key_protected") && e.contains("canonical keyId")),
            "boot must reject a protection marker name that cannot decode to a keyId: {migration:?}"
        );
        assert!(scan.is_none(), "the scan never runs behind an unparsable registry");

        // 解锁：加载钥时要读保护标记判断形态，坏名字让解锁本身报 corrupt；
        // 即便直接进入解锁后的退役扫描，完整快照同样 Err。
        let slots = fresh_slots();
        let unlocked = unlock_target_guarded(root, &pem, None, "", &slots);
        assert!(
            matches!(&unlocked, Err(e) if e.contains("identity_key_protected") && e.contains("canonical keyId")),
            "the unlock must report the corrupt protection marker table: {unlocked:?}"
        );
        let after_unlock = ks::retire_legacy_identity_pem_unlocked(root, &pem, "");
        assert!(
            matches!(&after_unlock, Err(e) if e.contains("identity_key_protected") && e.contains("canonical keyId")),
            "the unlock-path scan must stop on the bad marker name: {after_unlock:?}"
        );

        // 删除前确认：确认门只从这份快照拿表——快照 Err，任何删除决策都到不了。
        let snapshot = ks::read_registry_snapshot(root)
            .err()
            .expect("the pre-delete snapshot must refuse the bad name");
        assert!(
            snapshot.contains("identity_key_protected") && snapshot.contains("canonical keyId"),
            "{snapshot}"
        );

        // 一切原样：PEM、两个登记钥文件与注册表字节都不动。
        assert!(
            pem.exists(),
            "a corrupt marker name must never authorize the pem deletion"
        );
        assert!(ks::key_file_path(root, &k1_id).exists());
        assert!(ks::key_file_path(root, &k2_id).exists());
        assert_eq!(
            std::fs::read(&registry).unwrap(),
            corrupt_raw,
            "no path rewrites a registry it cannot fully parse"
        );
    }

    /// codex r4 P2（修复 7）：注册表自带的退役记账带非规范 keyId（r3-n 的
    /// `v4:?` 漏洞在新机制的对应物）——记账款是结构的一部分，malformed /
    /// 非规范值直接 corrupt：登记失败、迁移失败、扫描 Err 且 PEM 保留。
    /// 绝不把坏值当「另一把钥」放行。
    #[test]
    fn a_non_canonical_retirement_evidence_key_fails_the_registration_and_the_scan() {
        let (dir, pem, _k1) = migrated_root();
        // 手工把记账字段改成坏 keyId（标准 base64 的 `+/`、路径成分、垃圾）。
        for bad in ["a+b/cd==notcanonical", "with/path", "v4:?"] {
            let registry = ks::registry_path(dir.path());
            let mut cfg: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&registry).unwrap()).unwrap();
            cfg["identity_pem_retired"] =
                serde_json::json!({ bad: "remove" });
            std::fs::write(&registry, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();

            // 登记（追加导入）必须失败：带着无法解析的删除记账不能证明撤销。
            // plan 阶段的迁移检查就会读记账（corrupt 先露头），plan Ok 时
            // apply 也必须失败。
            let third = Identity::generate();
            let plan = plan_key_import(
                dir.path(),
                &pem,
                &third.to_pkcs8_pem().unwrap(),
                Some(&format!("third-{}", ks::key_id_of(&third))),
                None,
                None,
            );
            match plan {
                Err(err) => assert!(
                    err.contains("identity config corrupt"),
                    "the non-canonical evidence key {bad:?} must fail the registration: {err}"
                ),
                Ok(plan) => {
                    let err = apply_key_import(dir.path(), &pem, &plan).unwrap_err();
                    assert!(
                        err.contains("identity config corrupt"),
                        "the non-canonical evidence key {bad:?} must fail the registration: {err}"
                    );
                }
            }
            assert!(!store_has(&dir, ks::key_id_of(&third)));

            // 迁移检查必须失败（corrupt 也要在启动检查露头）。
            assert!(
                crate::identity_keystore::migrate_legacy_identity_pem(dir.path(), &pem).is_err(),
                "the migration check must surface the corrupt evidence ({bad:?})"
            );

            // 扫描 Err 传播、PEM 保留。
            assert!(
                crate::identity_keystore::retire_legacy_identity_pem(dir.path(), &pem).is_err(),
                "the scan must not act on corrupt evidence ({bad:?})"
            );
            assert!(pem.exists(), "the pem stays while the evidence is corrupt");
        }
    }

    fn store_has(dir: &tempfile::TempDir, key_id: String) -> bool {
        ks::read_store(dir.path())
            .unwrap()
            .keys
            .iter()
            .any(|k| k.key_id == key_id)
    }

    /// codex r4 P2（修复 5 三组对照之三）：重新登记在同一提交撤销记账。
    /// 删除 A 提交成功（记账 {A: remove}、A 的 key 文件已清、pem 留给扫描）
    /// 之后重新导入 A：记账随导入提交消失；此后注册表回退到「只有 B、无 A、
    /// 无记账」的导入前快照，扫描不得凭任何旧依据删 pem(A)。
    #[test]
    fn re_registering_a_key_revokes_its_retirement_evidence_and_a_rollback_then_keeps_the_pem() {
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        // reset(A → B)：pem 原样留到下个会话，记账 {A: replace} 已随注册表提交。
        let plan = plan_reset_identity(dir.path(), &pem).unwrap();
        let _fresh = apply_reset_identity(dir.path(), &pem, &plan, &fresh_slots()).unwrap();
        assert_eq!(
            ks::read_pem_retired_ops(dir.path()).unwrap().get(&k1_id),
            Some(&"replace".to_string()),
            "the committed reset must carry the retirement evidence for A"
        );

        // 重新导入 A（新增 key，非替换）：「登记即撤销」——记账随导入的
        // 注册表提交一起消失。
        let plan_import = plan_key_import(
            dir.path(),
            &pem,
            &k1.to_pkcs8_pem().unwrap(),
            Some("re-import A"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(plan_import.key_id, k1_id);
        apply_key_import(dir.path(), &pem, &plan_import).unwrap();
        assert!(
            ks::read_pem_retired_ops(dir.path()).unwrap().is_empty(),
            "re-registering A must revoke the retirement evidence in the same commit"
        );

        // 注册表回退到「只有 B、无 A」的导入前快照（模拟注册表回滚）：把 A
        // 的登记项移除并写回，等价于回退到导入前。写回路径同样走注入层——
        // 快照里没有记账，回滚后的世界自然无授权。
        let mut rolled_back = ks::read_store(dir.path()).unwrap();
        registry::remove_entry(&mut rolled_back, &k1_id).unwrap();
        {
            let _guard = crate::identity_keystore::identity_store_write_lock();
            ks::write_store(dir.path(), &rolled_back).unwrap();
        }

        // 启动扫描：keyId 不在注册表、无依据 → 保留 pem。
        assert!(
            matches!(
                crate::identity_keystore::retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
                crate::identity_keystore::RetirementOutcome::Kept(_)
            ),
            "a registry rollback must not resurrect the revoked evidence: the pem stays"
        );
        assert!(pem.exists());
    }

    /// 只有标记没有 PEM：标记是孤立状态，PEM 消失的扫描要顺手清掉它。
    #[test]
    fn an_orphan_stale_marker_without_a_pem_is_cleared() {
        let dir = tempfile::TempDir::new().unwrap();
        let pem = dir.path().join("identity.pem");
        std::fs::write(dir.path().join("identity_pem_stale"), "someKeyId").unwrap();
        assert_eq!(
            crate::identity_keystore::retire_legacy_identity_pem(dir.path(), &pem).unwrap(),
            crate::identity_keystore::RetirementOutcome::NoLegacyFile
        );
        assert!(!dir.path().join("identity_pem_stale").exists());
    }

    #[test]
    fn reset_replaces_the_explicit_default_in_a_multi_key_registry() {
        let (dir, pem, k1, _k2, k2_id) = two_key_default_second();
        let k1_id = ks::key_id_of(&k1);
        // Bind a device to the NON-default key — the reset must still work
        // (only the DEFAULT key's references refuse it).
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k1_id).unwrap();
        write_store_locked(dir.path(), &store);

        let plan = plan_reset_identity(dir.path(), &pem).unwrap();
        let fresh = apply_reset_identity(dir.path(), &pem, &plan, &fresh_slots()).unwrap();
        let fresh_id = ks::key_id_of(&fresh);
        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(after.keys.len(), 2, "k1 (bound) + the fresh key");
        assert!(after.keys.iter().any(|k| k.key_id == k1_id));
        assert!(!after.keys.iter().any(|k| k.key_id == k2_id));
        assert_eq!(after.default_key_id.as_deref(), Some(fresh_id.as_str()));
        assert!(!ks::key_file_path(dir.path(), &k2_id).exists());
        assert!(ks::key_file_path(dir.path(), &k1_id).exists());
        // The bound device's snapshot still pins k1 (untouched by the reset).
        let version = registry::effective_version(&after, SCOPE, "dev-1");
        assert_eq!(
            registry::validate_snapshot(&after, SCOPE, "dev-1", Some(&k1_id), version).unwrap(),
            k1_id
        );
    }

    #[test]
    fn export_plan_pins_target_fingerprint_and_lock_state() {
        let (dir, pem, _k1, _k2, k2_id) = two_key_default_second();

        // No keyId: the implicit default (k2), fingerprint from public data.
        let (target, fp) = plan_export(dir.path(), &pem, None, &fresh_slots()).unwrap();
        assert!(matches!(&target, TargetKey::Registered(e) if e.key_id == k2_id));

        // Explicit keyId: that entry, its fingerprint; unknown refused.
        let (target, k2_fp) = plan_export(dir.path(), &pem, Some(&k2_id), &fresh_slots()).unwrap();
        assert!(matches!(&target, TargetKey::Registered(e) if e.key_id == k2_id));
        assert_eq!(k2_fp, fp);
        assert_eq!(
            plan_export(dir.path(), &pem, Some("ghost"), &fresh_slots()).unwrap_err(),
            "identity_key_not_found"
        );

        // A locked container refuses passphrase_required BEFORE any dialog.
        let (dir2, pem2, k1, _b, k2b_id) = two_key_default_second();
        seal_key_as_container(dir2.path(), &k1, "k1-pass");
        mark_protected(dir2.path(), &ks::key_id_of(&k1));
        assert_eq!(
            plan_export(
                dir2.path(),
                &pem2,
                Some(&ks::key_id_of(&k1)),
                &fresh_slots()
            )
            .unwrap_err(),
            "passphrase_required"
        );
        // Unlocked, the same plan succeeds and the apply loads the key.
        let slots = fresh_slots();
        slots.publish(&ks::key_id_of(&k1), k1.clone());
        let (target, _fp) =
            plan_export(dir2.path(), &pem2, Some(&ks::key_id_of(&k1)), &slots).unwrap();
        let loaded = load_export_target(
            dir2.path(),
            &pem2,
            Some(&ks::key_id_of(&k1)),
            &target,
            &slots,
        )
        .unwrap();
        assert_eq!(loaded.fingerprint(), k1.fingerprint());
        // Drift: a different target than planned refuses.
        let err =
            load_export_target(dir2.path(), &pem2, Some(&k2b_id), &target, &slots).unwrap_err();
        assert!(err.starts_with("identity_binding_changed"), "{err}");
    }

    #[test]
    fn import_replace_replaces_default_and_keeps_legacy_pem_arm() {
        // Registry world: the default key is replaced, shape preserved, old
        // key file destroyed, follower versions move.
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        let store_before = ks::read_store(dir.path()).unwrap();
        let version_before = registry::effective_version(&store_before, SCOPE, "dev-1");
        let imported = Identity::generate();
        let outcome = apply_import_replace(
            dir.path(),
            &pem,
            &imported,
            &fresh_slots(),
            &ImportExpectation::current(dir.path(), &pem).unwrap(),
        )
        .unwrap();
        let new_key_id = ks::key_id_of(&imported);
        assert_eq!(
            outcome,
            ImportReplaceOutcome::ReplacedDefault {
                old_key_id: k1_id.clone(),
                new_key_id: new_key_id.clone()
            }
        );
        let after = ks::read_store(dir.path()).unwrap();
        assert_eq!(after.keys.len(), 1);
        assert_eq!(after.keys[0].key_id, new_key_id);
        assert_eq!(after.default_key_id, None);
        assert!(!ks::key_file_path(dir.path(), &k1_id).exists());
        assert!(registry::effective_version(&after, SCOPE, "dev-1") > version_before);
        // The imported key now answers the default view.
        assert_eq!(
            registry_default_fingerprint(dir.path()).unwrap().unwrap(),
            imported.fingerprint()
        );

        // Empty-registry world: the historical pem replacement.
        let (dir2, pem2) = setup_root();
        let imported2 = Identity::generate();
        assert_eq!(
            apply_import_replace(
                dir2.path(),
                &pem2,
                &imported2,
                &fresh_slots(),
                // fresh install: no registry, no pem → LegacyPem { None }
                &ImportExpectation::current(dir2.path(), &pem2).unwrap(),
            )
            .unwrap(),
            ImportReplaceOutcome::LegacyPem
        );
        assert_eq!(
            std::fs::read(&pem2).unwrap(),
            imported2.to_pkcs8_pem().unwrap().as_bytes()
        );
        assert!(!ks::registry_path(dir2.path()).exists());
    }

    #[test]
    fn import_replace_refuses_a_bound_default_key() {
        let (dir, pem, k1) = migrated_root();
        let k1_id = ks::key_id_of(&k1);
        let mut store = ks::read_store(dir.path()).unwrap();
        registry::set_binding(&mut store, SCOPE, "dev-1", &k1_id).unwrap();
        write_store_locked(dir.path(), &store);
        let err = apply_import_replace(
            dir.path(),
            &pem,
            &Identity::generate(),
            &fresh_slots(),
            &ImportExpectation::current(dir.path(), &pem).unwrap(),
        )
        .unwrap_err();
        assert!(err.starts_with("identity_key_in_use"), "{err}");
        assert_eq!(ks::read_store(dir.path()).unwrap().keys.len(), 1);
    }

    #[test]
    fn comment_keys_and_default_public_data_shapes() {
        // Per-key comment keys + the legacy fallback resolution.
        assert_eq!(identity_comment_storage_key(""), "identity_comment");
        assert_eq!(
            identity_comment_storage_key("abc123"),
            "identity_comment:abc123"
        );
        assert_eq!(
            resolve_identity_comment(Some(" per ".into()), None),
            Some(" per ".into())
        );
        assert_eq!(
            resolve_identity_comment(None, Some("legacy".into())),
            Some("legacy".into())
        );
        assert_eq!(
            resolve_identity_comment(Some("   ".into()), Some("legacy".into())),
            Some("legacy".into()),
            "a blank per-key comment must not shadow the legacy one"
        );
        assert_eq!(resolve_identity_comment(None, None), None);

        // Registry-default public data: b64 + legacy-hex fingerprint forms
        // match the identity's own computations, from PUBLIC data alone.
        let (dir, _pem, k1) = migrated_root();
        assert_eq!(
            registry_default_public_key_b64(dir.path())
                .unwrap()
                .unwrap(),
            k1.public_key_b64()
        );
        assert_eq!(
            registry_default_fingerprint(dir.path()).unwrap().unwrap(),
            k1.fingerprint()
        );
        // Empty registry: None (the legacy pem path owns it).
        let (dir2, _pem2) = setup_root();
        assert_eq!(registry_default_fingerprint(dir2.path()).unwrap(), None);
        assert_eq!(registry_default_public_key_b64(dir2.path()).unwrap(), None);

        // SAR P3-2: bindings present → the context-free default getters
        // refuse with the sign paths' guard instead of leaking the default
        // key's public data (b2a §2 semantics extended to these readers).
        let (dir3, _pem3, _k3) = migrated_root();
        let any_key = ks::read_store(dir3.path()).unwrap().keys[0].key_id.clone();
        {
            let mut store = ks::read_store(dir3.path()).unwrap();
            registry::set_binding(&mut store, SCOPE, "dev-1", &any_key).unwrap();
            write_store_locked(dir3.path(), &store);
        }
        let err = registry_default_fingerprint(dir3.path()).unwrap_err();
        assert!(err.starts_with("identity_context_required"), "{err}");
        let err = registry_default_public_key_b64(dir3.path()).unwrap_err();
        assert!(err.starts_with("identity_context_required"), "{err}");
    }

    /// Every step-6 dialog body names a fingerprint and stays bilingual.
    #[test]
    fn step6_dialogs_carry_fingerprints_in_both_languages() {
        let (dir, pem, k1) = migrated_root();
        let plan = plan_reset_identity(dir.path(), &pem).unwrap();
        let zh = reset_dialog_message(&plan, true);
        assert!(zh.contains("当前指纹"), "{zh}");
        assert!(zh.contains(&k1.ssh_fingerprint()), "{zh}");
        let en = reset_dialog_message(&plan, false);
        assert!(en.contains("Current fingerprint:"), "{en}");

        let gplan = plan_key_generate(dir.path(), &pem, None, &protect(None, true)).unwrap();
        assert!(key_generate_dialog_message(&gplan.fingerprint, true).contains("明文"));
        assert!(
            key_generate_dialog_message(&gplan.fingerprint, false).contains("unprotected"),
            "EN copy must name the unprotected storage"
        );

        let imported = Identity::generate();
        let iplan = plan_key_import(
            dir.path(),
            &pem,
            &imported.to_pkcs8_pem().unwrap(),
            None,
            Some(&protect(Some("p"), false)),
            None,
        )
        .unwrap();
        assert!(key_import_dialog_message(&iplan, true).contains("口令保护容器"));
        assert!(key_import_dialog_message(&iplan, false).contains("Fingerprint: "));

        // k1 is the lone implicit default → remove refused; add a second key
        // first, which also gives the remove/strip dialogs a legal target.
        let k1_id = ks::key_id_of(&k1);
        let err = plan_key_remove(&ks::read_store(dir.path()).unwrap(), &k1_id).unwrap_err();
        assert!(err.starts_with("identity_default_key_in_use"), "{err}");
        let k2 = Identity::generate();
        let k2_id = register_second_key(dir.path(), &k2);
        let store = ks::read_store(dir.path()).unwrap();
        let rplan = plan_key_remove(&store, &k1_id).unwrap();
        assert!(key_remove_dialog_message(&rplan, true).contains("不会自动撤销"));
        assert!(key_remove_dialog_message(&rplan, false).contains("NOT revoked"));

        seal_key_as_container(dir.path(), &k2, "k2-pass");
        mark_protected(dir.path(), &k2_id);
        let pplan = plan_key_set_protection(
            dir.path(),
            &store,
            &k2_id,
            &protect(None, true),
            Some("k2-pass"),
        )
        .unwrap()
        .expect("strip plan");
        assert!(key_protection_off_dialog_message(&pplan, true).contains("明文"));
        assert!(key_protection_off_dialog_message(&pplan, false).contains("plaintext"));
    }
}
