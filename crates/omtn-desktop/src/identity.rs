use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use ed25519_dalek::SigningKey;
use omt_common::identity_signature::IdentitySigningKey;
use serde::Deserialize;
use ssh_key::{private::KeypairData, HashAlg, LineEnding, PrivateKey};
use tauri::Emitter;
use tauri::{Manager, State};

use crate::identity_registry::{self, IdentityKeyEntry, RegistryStore};

#[path = "../../omtn_identity.rs"]
mod shared;
use shared::{resolve_implicit_target, resolve_target_with, RegistryView};

/// Which key a command should operate on, supplied by (new) omta alongside
/// the payload. Old pages send nothing (`key_ref: None`) — that absence is
/// exactly what the B2-a compat guard detects (contract §2: a legacy page
/// must not silently sign with the default key while device overrides
/// exist).
///
/// `global: true` is the explicit "I mean the default/auto identity" marker
/// used by the flows the contract §1.2/§4 pins to the global identity
/// (first device pairing, settings pages, import verification). Only new
/// pages know to send it, so it cannot widen what a legacy page may do.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyRefParams {
    #[serde(default)]
    pub profile_id: Option<String>,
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
enum TargetKey {
    /// A registered entry (default, single implicit, or binding-selected).
    Registered(IdentityKeyEntry),
    /// Pure-auto single-key mode: the historical `~/.ssh` detection order.
    Auto,
}

const EMPTY_REGISTRY_TARGET: TargetKey = TargetKey::Auto;

/// One unlocked key slot (contract §1.2/§5: per-keyId slots). `path: None`
/// marks the auto-detected file.
#[derive(Debug, Clone, Default)]
pub struct KeySlot {
    pub signing_key: Option<IdentitySigningKey>,
    pub path: Option<PathBuf>,
    pub pubkey_ssh: String,
    /// Refreshed by every successful signature with this key; drives the
    /// plain idle lock.
    pub unlocked_at: Option<std::time::Instant>,
    /// High-risk ops only (authorize-pubkey, binding changes, export/import
    /// — contract §4). Refreshed ONLY by interactive unlock / confirm
    /// approval; background AUTH signing never touches it.
    pub last_user_unlock_at: Option<std::time::Instant>,
}

/// Cached identity state for the desktop app: unlocked key slots keyed by
/// keyId (the pure-auto key is keyed by the keyId derived at load time, so a
/// rotated auto file naturally lands in a fresh slot). A slot can never
/// disagree with itself about which key is active — the #227 single-slot
/// invariant becomes structural.
/// A per-REQUEST prompt record (issue #227, codex rounds 7-8): the failed
/// load of request `request_id` fixed not just THE file its prompt names
/// but the WHOLE identity the prompt showed — target keyId (empty =
/// pure-auto) and the default version at prompt time. Only that request —
/// its unlock success, its cancel or its retry-exhaustion — ends it, and
/// an unlock submission re-checks the record against the live store, so a
/// default switch or re-registration while the prompt is open invalidates
/// the prompt (contract §1.2) instead of unlocking whichever key the
/// default now resolves to.
/// The call context the record was created under — re-checked verbatim at
/// commit so a record and a re-resolution can never pass for DIFFERENT
/// identities (codex round 10, finding 2).
#[derive(Clone, Debug, PartialEq)]
pub enum RecordedCall {
    /// `{global:true}` read: the default identity, optionally naming a keyId.
    Global { pinned_key_id: Option<String> },
    /// Legacy context-free read.
    LegacyImplicit,
    /// A device-scoped read: the caller's binding context and the device
    /// effective version at prompt time.
    Device {
        scope: String,
        device: String,
        effective_version: u64,
    },
}

#[derive(Clone, Debug)]
pub struct PendingRequest {
    /// Which profile's prompt this is (issue #18). Requests are page-id
    /// keyed, so a prompt must also be validated against the calling
    /// window's profile — one profile must never complete another's unlock.
    pub profile_id: String,
    pub path: PathBuf,
    /// The keyId the prompt showed; empty string = pure-auto target.
    pub target_key_id: String,
    pub default_version: u64,
    pub call: RecordedCall,
    /// Cancelled (user cancel / retry exhaustion): a tombstone — a late
    /// unlock submission for this id is refused, never re-detected.
    pub cancelled: bool,
    /// Fulfilled by a successful unlock; late replays are refused.
    pub finished: bool,
    pub created: std::time::Instant,
}

/// Bound on the request table: prompts are user-interactive, so a handful
/// is normal; abandoned pages (crash, reload) must not accumulate forever.
/// When the table is full, terminal (finished/cancelled) records are
/// reclaimed first, then the oldest.
const PENDING_REQUESTS_CAP: usize = 64;

#[derive(Default)]
pub struct IdentityState {
    slots: Mutex<HashMap<String, KeySlot>>,
    /// Prompt records keyed by the page-generated unlock request id.
    pending_unlocks: Mutex<HashMap<String, PendingRequest>>,
    /// issue #16 W5-03: the path the user just chose in the NATIVE file
    /// picker — the only path [`identity_custom_key_set`] may read before a
    /// confirmation. Recorded by [`identity_custom_key_pick`], consumed by
    /// the matching `set` (single use), expiring with the pick window.
    ///
    /// Stored as the picker's own `PathBuf` and handed back as exactly that
    /// value, so the path that is consumed, probed, shown and persisted is
    /// one and the same (codex round 2: a `to_string_lossy` echo plus a
    /// `trim()` on the way back in could name a different file).
    picked_key_path: Mutex<Option<(u64, PathBuf, std::time::Instant)>>,
    /// issue #16 W5-04: wrong-passphrase throttle per key file. The page's
    /// own prompt caps a session at 3 submissions, but injected page JS can
    /// call `unlock_identity` directly — this counter lives where the
    /// passphrase is checked, so it cannot be bypassed from the page.
    pub unlock_throttle: Mutex<HashMap<PathBuf, UnlockThrottle>>,
}

impl IdentityState {
    fn global_identity_pubkey(&self) -> Result<ssh_key::PublicKey, String> {
        let store = current_store()?;
        match resolve_implicit_target(&store)? {
            // A registered entry IS its confirmed public key — with or without a
            // path. `load_and_publish` refuses to sign with anything else for ANY
            // registered entry (`identity_key_changed` when the file's key no
            // longer matches the entry's keyId), so an auto-marker entry whose
            // candidate file changed since must not vouch for the new file
            // (codex round 2: it used to fall through to the file's key).
            TargetKey::Registered(entry) => parse_pubkey_material(&entry.pubkey_ssh)
                .ok_or_else(|| "key_file_invalid: failed to parse confirmed public key".to_string()),
            // Pure auto: the first EXISTING candidate in the order
            // `find_ed25519_key` picks — minus the generation.
            TargetKey::Auto => {
                let path = auto_candidate_list()
                    .into_iter()
                    .find(|p| p.exists())
                    .ok_or_else(|| {
                        "key_file_unavailable: no terminal identity key found".to_string()
                    })?;
                // A loaded slot for exactly that file is the key the page was
                // handed; otherwise the file's own public half.
                let cached = self
                    .slots
                    .lock()
                    .unwrap()
                    .values()
                    .find(|slot| {
                        slot.signing_key.is_some() && slot.path.as_deref() == Some(path.as_path())
                    })
                    .and_then(|slot| parse_pubkey_material(&slot.pubkey_ssh));
                cached
                    .or_else(|| pubkey_of_private_file(&path))
                    .ok_or_else(|| "key_file_invalid: failed to read the identity key".to_string())
            }
        }
    }

    fn unlocked_keys<'a>(&self, store: &'a RegistryStore, profile_id: &str) -> std::collections::HashSet<&'a String> {
        let slots = self.slots.lock().unwrap();
        store
            .keys
            .iter()
            .filter(|entry| {
                slots
                    .get(&slot_key(profile_id, &entry.key_id))
                    .is_some_and(|slot| slot.signing_key.is_some())
            })
            .map(|entry| &entry.key_id)
            .collect()
    }

    fn discard_failed_request(&self, profile_id: &str, id: &str) {
        let mut pending = self.pending_unlocks.lock().unwrap();
        if pending.get(id).is_some_and(|request| request.profile_id == profile_id) {
            pending.remove(id);
        }
    }

    fn cancel_unlock(&self, profile_id: &str, request_id: &str) {
        // Keep a tombstone so a late submission cannot unlock a different file.
        let mut requests = self.pending_unlocks.lock().unwrap();
        if let Some(pin) = requests.get_mut(request_id).filter(|p| p.profile_id == profile_id) {
            pin.cancelled = true;
        }
    }

    fn sign_loaded(&self, profile_id: &str, key_id: &str, data: &[u8], approved: bool) -> Result<Vec<u8>, String> {
        let mut slots = self.slots.lock().unwrap();
        let slot = slots.get_mut(&slot_key(profile_id, key_id))
            .ok_or_else(|| "signing key not loaded".to_string())?;
        let key = slot.signing_key.as_ref()
            .ok_or_else(|| "signing key not loaded".to_string())?;
        let signature = key.sign(data);
        let now = std::time::Instant::now();
        slot.unlocked_at = Some(now);
        // Background signatures must not extend interactive authorization.
        if approved {
            slot.last_user_unlock_at = Some(now);
        }
        Ok(signature)
    }

    fn record_pending_request_for(&self,
        profile_id: &str,
        request_id: &str,
        path: PathBuf,
        target_key_id: String,
        default_version: u64,
        call: RecordedCall,
    ) -> Result<(), String> {
        let mut requests = self.pending_unlocks.lock().unwrap();
        // Replays must not resurrect a spent or cancelled request.
        if requests.contains_key(request_id) {
            return Err("unlock request id already used — start a new request".to_string());
        }
        if requests.len() >= PENDING_REQUESTS_CAP {
            // Reclaim terminal records first, then the oldest by creation time.
            let terminal: Vec<String> = requests
                .iter()
                .filter(|(_, r)| r.cancelled || r.finished)
                .map(|(k, _)| k.clone())
                .collect();
            for k in terminal {
                requests.remove(&k);
            }
            while requests.len() >= PENDING_REQUESTS_CAP {
                let oldest = requests
                    .iter()
                    .min_by_key(|(_, r)| r.created)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => {
                        requests.remove(&k);
                    }
                    None => break,
                }
            }
        }
        requests.insert(
            request_id.to_string(),
            PendingRequest {
                profile_id: profile_id.to_string(),
                path,
                target_key_id,
                default_version,
                call,
                cancelled: false,
                finished: false,
                created: std::time::Instant::now(),
            },
        );
        Ok(())
    }

    fn auto_unlock_path_for(&self,
        profile_id: &str,
        request_id: Option<&str>,
    ) -> Result<PathBuf, String> {
        if let Some(rid) = request_id {
            let pin = self.pending_unlocks.lock().unwrap().get(rid).cloned();
            if let Some(pin) = pin.filter(|pin| pin.profile_id == profile_id) {
                if pin.cancelled {
                    return Err("unlock request was cancelled — retry".to_string());
                }
                if pin.path.exists() {
                    return Ok(pin.path);
                }
                return Err(format!(
                    "key_file_unavailable: the key file the prompt named is gone: {}",
                    pin.path.display()
                ));
            }
        }
        find_terminal_key_for(profile_id)
            .ok_or_else(|| "no terminal identity key is available for this profile".to_string())
    }

    fn load_and_publish_for(&self,
        profile_id: &str,
        path: &std::path::Path,
        entry: Option<&IdentityKeyEntry>,
    ) -> Result<(String, String), String> {
        // A cached key stays pinned until eviction. A cold load rechecks the file.
        {
            let slots = self.slots.lock().unwrap();
            let hit = slots.iter().find(|(id, slot)| {
                slot_belongs_to(id, profile_id)
                    && slot.signing_key.is_some()
                    && slot.path.as_deref() == Some(path)
                    && match entry {
                        Some(entry) => slot_key_id(id) == entry.key_id,
                        None => true,
                    }
            });
            if let Some((id, slot)) = hit {
                return Ok((slot_key_id(id).to_string(), slot.pubkey_ssh.clone()));
            }
        }

        let private_key = load_private_key(path, None)?;
        let signing_key = extract_signing_key(&private_key)?;
        let pubkey_ssh = private_key
            .public_key()
            .to_openssh()
            .map_err(|e| format!("key_file_invalid: failed to encode public key: {e}"))?;
        let key_id = identity_registry::key_id_from_pubkey(private_key.public_key())?;

        // #227 B1: an explicit key file must still hold the PUBLIC KEY the user
        // confirmed. A swapped or re-pointed file stops signing here — never
        // silently signs with a different identity.
        if let Some(entry) = entry {
            if let Some(confirmed_path) = &entry.path {
                check_entry_binding(confirmed_path, path, &entry.pubkey_ssh, &pubkey_ssh)?;
            }
            if entry.key_id != key_id {
                return Err("identity_key_changed: the registered key file no longer matches its keyId — re-confirm it in Settings".to_string());
            }
        }

        // Publish. A pre-existing slot for the same keyId keeps its interactive
        // unlock stamp; everything else refreshes.
        let mut slots = self.slots.lock().unwrap();
        let slot = slots.entry(slot_key(profile_id, &key_id)).or_default();
        slot.signing_key = Some(signing_key);
        slot.path = Some(path.to_path_buf());
        slot.pubkey_ssh = pubkey_ssh.clone();
        slot.unlocked_at = Some(std::time::Instant::now());
        Ok((key_id, pubkey_ssh))
    }

    fn user_unlock_stale_for_profile(&self,
        profile_id: &str,
        target: &TargetKey,
    ) -> Option<()> {
        let mut slots = self.slots.lock().unwrap();
        let mut stale = None;
        match target {
            TargetKey::Registered(entry) => {
                if let Some(slot) = slots.get_mut(&slot_key(profile_id, &entry.key_id)) {
                    if slot_user_unlock_expired(slot) {
                        stale = Some(());
                    }
                }
            }
            TargetKey::Auto => {
                for (id, slot) in slots.iter_mut() {
                    if slot_belongs_to(id, profile_id) && slot_user_unlock_expired(slot) {
                        stale = Some(());
                    }
                }
            }
        }
        stale
    }

    fn fingerprint_for_profile(&self,
        profile_id: &str,
        key_ref: Option<&KeyRefParams>,
        request_id: Option<&str>,
    ) -> Result<String, String> {
        // The fingerprint is computed from the pubkey the load RESOLVED — never
        // re-read from the file, which may already hold a different key than the
        // cached signing identity (codex review round 2). A live prompt record
        // owns the description: compute from ITS file (readable without a
        // passphrase for plain keys; encrypted ones fail as before).
        // COLD path: read an EXISTING file only — never generate a key (codex
        // round 11, finding 2). An encrypted file still exposes its public key
        // header, so a locked key keeps describing itself.
        let read_existing = |path: &std::path::Path| {
            read_private_key(path)?
                .public_key()
                .to_openssh()
                .map_err(|e| format!("key_file_invalid: failed to encode public key: {e}"))
        };
        // Full-pubkey drift check shared by the cold and live-record paths: a
        // description of a REGISTERED identity must refuse to describe a file
        // that no longer holds the confirmed key (round 13).
        let ensure_confirmed = |pubkey: &str, confirmed: &str| -> Result<(), String> {
            let registered = ssh_key::PublicKey::from_openssh(confirmed)
                .map_err(|e| format!("key_file_invalid: failed to parse key: {e}"))?;
            let live = ssh_key::PublicKey::from_openssh(pubkey)
                .map_err(|e| format!("key_file_invalid: failed to parse key: {e}"))?;
            if !identity_registry::same_public_key(&registered, &live) {
                return Err("identity_key_changed: the registered key file no longer holds the confirmed public key — re-confirm it in Settings".to_string());
            }
            Ok(())
        };
        let pubkey = match request_id
            .and_then(|rid| self.pending_unlocks.lock().unwrap().get(rid).cloned())
            .filter(|req| req.profile_id == profile_id)
        {
            Some(req) if !req.cancelled && !req.finished => {
                let pubkey = read_existing(&req.path)?;
                // A registered request still describes the REGISTERED
                // identity: a swapped file behind the record's path must
                // surface identity_key_changed, not the new key's fingerprint.
                // PureAuto records (empty target keyId) keep the fixed-path
                // behavior (round 13).
                if !req.target_key_id.is_empty() {
                    let store = current_store_for(profile_id)?;
                    if let Some(entry) = store.keys.iter().find(|k| k.key_id == req.target_key_id) {
                        ensure_confirmed(&pubkey, &entry.pubkey_ssh)?;
                    }
                }
                pubkey
            }
            _ => {
                // Cache first (a loaded slot IS the confirmed key), else the
                // resolved target's registered path / an existing candidate.
                // current_store: takes the config lock — migration must be
                // serialized (codex round 12, finding 1).
                let store = current_store_for(profile_id)?;
                let target = resolve_key_info_target(&store, None, key_ref)?;
                let cached = match &target {
                    TargetKey::Registered(entry) => {
                        let slots = self.slots.lock().unwrap();
                        slots
                            .get(&slot_key(profile_id, &entry.key_id))
                            .filter(|s| s.signing_key.is_some())
                            .map(|s| s.pubkey_ssh.clone())
                    }
                    TargetKey::Auto => {
                        // Select the FILE first (same order as load), then only
                        // THAT file's cache — a cached lower-priority file must
                        // not shadow a higher-priority existing one (round 12,
                        // finding 3).
                        let found = auto_candidate_list_for(profile_id).into_iter().find(|p| p.exists());
                        match found {
                            Some(path) => {
                                let slots = self.slots.lock().unwrap();
                                slots
                                    .iter()
                                    .filter(|(id, _)| slot_belongs_to(id, profile_id))
                                    .map(|(_, s)| s)
                                    .find(|s| {
                                        s.path.as_ref().and_then(|sp| sp.to_str())
                                            == Some(path.to_str().unwrap_or(""))
                                            && s.signing_key.is_some()
                                    })
                                    .map(|s| s.pubkey_ssh.clone())
                            }
                            None => None,
                        }
                    }
                };
                match cached {
                    Some(pubkey) => pubkey,
                    None => {
                        // SAME target selection as the load path: Registered →
                        // its registered path; Auto → the highest-priority
                        // EXISTING candidate (cache is only consulted for THAT
                        // target — round 12, finding 3). The cold read then
                        // verifies the file still holds the REGISTERED public
                        // key; a drifted file surfaces identity_key_changed
                        // instead of quietly describing a different identity
                        // (round 12, finding 2).
                        let (file, confirmed): (std::path::PathBuf, Option<String>) = match &target {
                            TargetKey::Registered(entry) => match &entry.path {
                                Some(path) => (PathBuf::from(path), Some(entry.pubkey_ssh.clone())),
                                None => {
                                    let found = auto_candidate_list_for(profile_id)
                                        .into_iter()
                                        .find(|p| p.exists())
                                        .ok_or_else(|| {
                                            "key_file_unavailable: no terminal identity key found"
                                                .to_string()
                                        })?;
                                    (found, None)
                                }
                            },
                            TargetKey::Auto => {
                                let found = auto_candidate_list_for(profile_id)
                                    .into_iter()
                                    .find(|p| p.exists())
                                    .ok_or_else(|| {
                                        "key_file_unavailable: no terminal identity key found"
                                            .to_string()
                                    })?;
                                (found, None)
                            }
                        };
                        let pubkey = read_existing(&file)?;
                        if let Some(confirmed) = &confirmed {
                            ensure_confirmed(&pubkey, confirmed)?;
                        }
                        pubkey
                    }
                }
            }
        };
        let key = ssh_key::PublicKey::from_openssh(&pubkey)
            .map_err(|e| format!("key_file_invalid: failed to parse public key: {e}"))?;
        let fp = key.fingerprint(HashAlg::Sha256);
        Ok(fp.to_string())
    }

    fn unlock_target_for(&self,
        profile_id: &str,
        passphrase: String,
        target: &TargetKey,
        call: UnlockCall<'_>,
        request_id: Option<&str>,
        _gen: u64,
    ) -> Result<String, String> {
        // ENTRY check (advisory fast-fail; the authoritative re-check happens in
        // the commit section): a carried id must be LIVE.
        let pinned_request = match request_id {
            Some(rid) => {
                let record = self.pending_unlocks.lock().unwrap().get(rid).cloned();
                if record.as_ref().is_some_and(|r| r.profile_id != profile_id) {
                    return Err("unknown unlock request — start a new one".to_string());
                }
                match record {
                    Some(r) if r.cancelled => {
                        return Err("unlock request was cancelled — retry".to_string());
                    }
                    Some(r) if r.finished => {
                        return Err("unlock request already completed — start a new one".to_string());
                    }
                    Some(r) => Some(r),
                    None => return Err("unknown unlock request — start a new one".to_string()),
                }
            }
            None => None,
        };
        // The path: the record's file (the prompt named it) or the resolved
        // target's file for legacy id-less calls.
        let path = match &pinned_request {
            Some(req) => {
                if !req.path.exists() {
                    return Err(format!(
                        "key_file_unavailable: the key file the prompt named is gone: {}",
                        req.path.display()
                    ));
                }
                req.path.clone()
            }
            None => match &target {
                TargetKey::Registered(entry) => entry
                    .path
                    .clone()
                    .map(PathBuf::from)
                    .or_else(|| find_terminal_key_for(profile_id))
                    .ok_or("no terminal identity key found under ~/.ssh")?,
                TargetKey::Auto => self.auto_unlock_path_for( profile_id, None)?,
            },
        };
        // Confirmed binding of the entry THE PROMPT NAMED (record) or the
        // resolved entry (legacy).
        let confirmed: Option<(String, String)> = match &pinned_request {
            Some(req) if !req.target_key_id.is_empty() => {
                let store_now = current_store_for(profile_id)?;
                store_now
                    .keys
                    .iter()
                    .find(|k| k.key_id == req.target_key_id)
                    .and_then(|e| e.path.clone().map(|p| (p, e.pubkey_ssh.clone())))
            }
            Some(_) => None,
            None => match &target {
                TargetKey::Registered(entry) => {
                    entry.path.clone().map(|p| (p, entry.pubkey_ssh.clone()))
                }
                TargetKey::Auto => None,
            },
        };

        // Slow path (KDF decrypt) outside the lock.
        // issue #16 W5-04: too many wrong passphrases for this file lately →
        // refuse before the KDF, with the same answer a wrong passphrase gets
        // (the page's prompt re-asks either way; nothing here tells a probing
        // page whether its guess was even tried).
        //
        // The permit lives to the end of this function: every return path below
        // (success, any failure) frees the key's single in-flight slot.
        let _permit = self
            .unlock_admitted(&path, std::time::Instant::now())
            .map_err(str::to_string)?;
        let private_key = match load_private_key(&path, Some(&passphrase)) {
            Ok(key) => key,
            Err(err) if err == "passphrase_invalid" => {
                self.unlock_failed(&path, std::time::Instant::now());
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        // The passphrase decrypted the file: it was right — clear the throttle
        // before the commit section, which may still refuse for binding reasons.
        self.unlock_succeeded(&path);
        let signing_key = extract_signing_key(&private_key)?;
        let pubkey_ssh = private_key
            .public_key()
            .to_openssh()
            .map_err(|e| format!("key_file_invalid: failed to encode public key: {e}"))?;
        let key_id_resolved = identity_registry::key_id_from_pubkey(private_key.public_key())?;

        // COMMIT SECTION under the config write lock: the world must still be
        // the one the resolution vouched for.
        let published = {
            let _guard = crate::omta_config_write_lock();
            let store = store_snapshot_assuming_lock_for(profile_id)?;
            // NOTE: the authoritative live-record check happens AFTER the slots
            // lock below, under one pending guard held through publish+consume —
            // cancel/reclaim between check and publish is impossible then
            // (codex round 11, finding 3).
            if let Some(req) = &pinned_request {
                // The record's world, checked with the record's OWN call context
                // (round 10, finding 2 — no separate re-resolution check that
                // could pass for a different identity). The re-resolved target
                // must also AGREE with the record.
                if target_key_id(target) != req.target_key_id {
                    return Err("identity_binding_changed".to_string());
                }
                match &req.call {
                    RecordedCall::Device {
                        scope,
                        device,
                        effective_version,
                    } => {
                        // Same snapshot rule as every other command: the device
                        // must still observe the SAME effective identity AND
                        // version the prompt showed (contract §1.2).
                        let still = identity_registry::validate_snapshot(
                            &store,
                            scope,
                            device,
                            if req.target_key_id.is_empty() {
                                None
                            } else {
                                Some(req.target_key_id.as_str())
                            },
                            *effective_version,
                        );
                        if still.is_err() {
                            return Err("identity_binding_changed".to_string());
                        }
                        if store.default_version != req.default_version {
                            return Err("identity_binding_changed".to_string());
                        }
                    }
                    RecordedCall::Global { pinned_key_id } => {
                        let still = resolve_implicit_target(&store)?;
                        if let (TargetKey::Registered(entry), Some(p)) = (&still, pinned_key_id) {
                            if entry.key_id != *p {
                                return Err("identity_binding_changed".to_string());
                            }
                        }
                        if target_key_id(&still) != req.target_key_id
                            || store.default_version != req.default_version
                        {
                            return Err("identity_binding_changed".to_string());
                        }
                    }
                    RecordedCall::LegacyImplicit => {
                        if !store.bindings.is_empty() {
                            return Err(
                                "identity_context_required: this page has no device context while a per-device key binding exists — update the app page to continue"
                                    .to_string(),
                            );
                        }
                        let still = resolve_implicit_target(&store)?;
                        if target_key_id(&still) != req.target_key_id
                            || store.default_version != req.default_version
                        {
                            return Err("identity_binding_changed".to_string());
                        }
                    }
                }
            } else {
                match call {
                    UnlockCall::RecordChecked => unreachable!("record-checked without a record"),
                    UnlockCall::Snapshot(kr) => {
                        let still = resolve_target_with(&store, Some(kr))?;
                        if target_key_id(&still) != target_key_id(target) {
                            return Err("identity_binding_changed".to_string());
                        }
                    }
                    UnlockCall::Global {
                        pinned_key_id,
                        default_version,
                    } => {
                        let still = resolve_implicit_target(&store)?;
                        match (&still, pinned_key_id) {
                            (TargetKey::Registered(entry), Some(pinned)) if entry.key_id != pinned => {
                                return Err("identity_binding_changed".to_string());
                            }
                            _ => {}
                        }
                        // The keyId alone cannot see a default A→B→A: the
                        // version captured before the decrypt must not have
                        // moved either.
                        if target_key_id(&still) != target_key_id(target)
                            || store.default_version != default_version
                        {
                            return Err("identity_binding_changed".to_string());
                        }
                    }
                    UnlockCall::BareKeyId => {
                        if let TargetKey::Registered(entry) = target {
                            // The entry the caller named must still exist, at
                            // the same path (a remove/re-register in between
                            // changed the world the unlock was asked about).
                            match store.keys.iter().find(|k| k.key_id == entry.key_id) {
                                Some(still) if still.path == entry.path => {}
                                _ => return Err("identity_binding_changed".to_string()),
                            }
                        }
                    }
                    UnlockCall::LegacyImplicit { default_version } => {
                        // A page without device context must not slip through
                        // when per-device bindings appeared while the prompt
                        // was open.
                        if !store.bindings.is_empty() {
                            return Err(
                                "identity_context_required: this page has no device context while a per-device key binding exists — update the app page to continue"
                                    .to_string(),
                            );
                        }
                        let still = resolve_implicit_target(&store)?;
                        if target_key_id(&still) != target_key_id(target)
                            || store.default_version != default_version
                        {
                            return Err("identity_binding_changed".to_string());
                        }
                    }
                }
            }
            // The unlock path publishes a signing key just like the cold-load
            // path — it must obey the same confirmed-pubkey binding, or an
            // unconfirmed replacement at the same path becomes signable (codex
            // review 2026-09-13). Full-key comparison (round 2: keyId alone is
            // an index, not the identity).
            if let Some((entry_path, confirmed_pubkey)) = &confirmed {
                check_entry_binding(entry_path, &path, confirmed_pubkey, &pubkey_ssh)?;
            }
            // Lock order: config → slots → pending. Keep pending locked from
            // validation through publication and consumption so cancel cannot race.
            let mut slots = self.slots.lock().unwrap();
            let mut requests = self.pending_unlocks.lock().unwrap();
            if let Some(rid) = request_id {
                match requests.get(rid) {
                    // Same INSTANCE the prompt showed (a recycled id re-registered
                    // a fresh record → created differs → refuse).
                    Some(r)
                        if pinned_request
                            .as_ref()
                            .is_some_and(|p| p.created != r.created) =>
                    {
                        return Err("unknown unlock request — start a new one".to_string());
                    }
                    Some(r) if r.cancelled => {
                        return Err("unlock request was cancelled — retry".to_string());
                    }
                    Some(r) if r.finished => {
                        return Err("unlock request already completed — start a new one".to_string());
                    }
                    Some(_) => {}
                    None => return Err("unknown unlock request — start a new one".to_string()),
                }
            }
            let slot = slots.entry(slot_key(profile_id, &key_id_resolved)).or_default();
            slot.signing_key = Some(signing_key);
            slot.path = Some(path.clone());
            slot.pubkey_ssh = pubkey_ssh.clone();
            slot.unlocked_at = Some(std::time::Instant::now());
            // INTERACTIVE unlock: this is the only path (besides a confirm
            // approval) that refreshes the high-risk stamp (contract §4).
            slot.last_user_unlock_at = Some(std::time::Instant::now());
            if let Some(rid) = request_id {
                requests.remove(rid);
            }
            true
        };
        let _ = published;

        Ok(pubkey_ssh)
    }

    fn drop_cached_identity_for(&self, profile_id: &str) {
        let mut slots = self.slots.lock().unwrap();
        slots.retain(|id, _| !slot_belongs_to(id, profile_id));
        let mut pending = self.pending_unlocks.lock().unwrap();
        pending.retain(|_, req| req.profile_id != profile_id);
    }
}

/// Wrong passphrases that never delay the next attempt (typos are free).
const UNLOCK_FREE_ATTEMPTS: u32 = 4;
/// Longest wait the exponential backoff reaches (one minute per attempt
/// after ~11 wrong passphrases).
const UNLOCK_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(60);
/// A key with no wrong attempt for this long starts over (a user who
/// mistyped yesterday is not punished today).
const UNLOCK_THROTTLE_QUIET: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Native wrong-passphrase bookkeeping for one key file.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UnlockThrottle {
    failures: u32,
    /// None, or the instant the next attempt is admitted.
    blocked_until: Option<std::time::Instant>,
    last_failure: Option<std::time::Instant>,
    /// An attempt for this key is decrypting right now (codex round 2). The
    /// backoff only means anything if a key has at most one attempt in
    /// flight: two calls admitted together both ran the KDF before either
    /// one was counted.
    in_progress: bool,
}

/// The in-flight slot an admitted unlock holds. Dropped on EVERY return path
/// of the attempt — success, failure or early exit — so a key can never be
/// left wedged in "busy".
#[must_use]
pub struct UnlockPermit<'a> {
    state: &'a IdentityState,
    path: PathBuf,
}

impl Drop for UnlockPermit<'_> {
    fn drop(&mut self) {
        self.state.unlock_finished(&self.path);
    }
}

impl std::fmt::Debug for UnlockPermit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnlockPermit").field("path", &self.path).finish()
    }
}

/// Refusal code of [`IdentityState::unlock_admitted`] when another attempt
/// for the same key is still running. Unlike `passphrase_invalid` it is not
/// a retry hint: the page must not count it as a wrong passphrase.
const UNLOCK_BUSY: &str =
    "unlock_busy: another unlock attempt for this key is still running — try again shortly";

/// Wait before the next attempt after `failures` wrong passphrases:
/// 0 while the free attempts last, then 1 s, 2 s, 4 s … capped.
fn unlock_backoff(failures: u32) -> std::time::Duration {
    match failures.checked_sub(UNLOCK_FREE_ATTEMPTS + 1) {
        None => std::time::Duration::ZERO,
        Some(exp) => {
            let exp = exp.min(16);
            std::time::Duration::from_secs(1 << exp).min(UNLOCK_BACKOFF_MAX)
        }
    }
}

/// How long a native pick authorizes its `identity_custom_key_set` call. The
/// page issues `set` right after `pick` returns; the confirmation itself may
/// then take as long as it likes (the pick is consumed when `set` starts).
const PICKED_KEY_PATH_TTL: std::time::Duration = std::time::Duration::from_secs(600);

impl IdentityState {
    /// issue #16 W5-04: reserve the ONE in-flight attempt for `path`, unless
    /// its backoff is running or another attempt for the same key is still
    /// decrypting. The deadline check and the reservation happen together
    /// under the lock (codex round 2: checking the deadline, releasing, and
    /// counting the failure only after the unlocked KDF let two simultaneous
    /// calls through). Checked BEFORE the key's KDF runs, so a refused
    /// attempt costs the caller nothing but the wait. The returned permit
    /// holds the slot until dropped; `Err` is the refusal code.
    fn unlock_admitted<'a>(
        &'a self,
        path: &std::path::Path,
        now: std::time::Instant,
    ) -> Result<UnlockPermit<'a>, &'static str> {
        let mut throttles = self.unlock_throttle.lock().unwrap();
        match throttles.get(path) {
            Some(t) if t.in_progress => return Err(UNLOCK_BUSY),
            // A throttled attempt reads exactly like a wrong passphrase —
            // nothing here tells a probing page whether its guess was tried.
            Some(t) if t.blocked_until.is_some_and(|until| now < until) => {
                return Err("passphrase_invalid")
            }
            _ => {}
        }
        throttles.entry(path.to_path_buf()).or_default().in_progress = true;
        Ok(UnlockPermit {
            state: self,
            path: path.to_path_buf(),
        })
    }

    /// Count one wrong passphrase for `path` and arm the backoff. Runs while
    /// the attempt's permit is still held, so the in-flight marker survives
    /// the quiet-period reset.
    fn unlock_failed(&self, path: &std::path::Path, now: std::time::Instant) {
        let mut throttles = self.unlock_throttle.lock().unwrap();
        let throttle = throttles.entry(path.to_path_buf()).or_default();
        if throttle
            .last_failure
            .is_some_and(|at| now.duration_since(at) > UNLOCK_THROTTLE_QUIET)
        {
            *throttle = UnlockThrottle {
                in_progress: throttle.in_progress,
                ..UnlockThrottle::default()
            };
        }
        throttle.failures = throttle.failures.saturating_add(1);
        throttle.last_failure = Some(now);
        throttle.blocked_until = Some(now + unlock_backoff(throttle.failures));
    }

    /// A correct passphrase clears the record for `path`. The in-flight
    /// marker stays until the attempt's permit is dropped.
    fn unlock_succeeded(&self, path: &std::path::Path) {
        let mut throttles = self.unlock_throttle.lock().unwrap();
        if let Some(throttle) = throttles.get_mut(path) {
            *throttle = UnlockThrottle {
                in_progress: throttle.in_progress,
                ..UnlockThrottle::default()
            };
        }
    }

    /// The attempt ended (permit dropped): free the slot, and drop a record
    /// that has nothing left to remember.
    fn unlock_finished(&self, path: &std::path::Path) {
        let mut throttles = self.unlock_throttle.lock().unwrap();
        if let Some(throttle) = throttles.get_mut(path) {
            throttle.in_progress = false;
            if *throttle == UnlockThrottle::default() {
                throttles.remove(path);
            }
        }
    }

    fn note_picked_key_path(&self, instance_id: u64, path: PathBuf) {
        *self.picked_key_path.lock().unwrap() = Some((instance_id, path, std::time::Instant::now()));
    }

    /// Consume the pending pick iff the page handed back exactly the string
    /// the picker returned and it is still fresh. Returns the PICKER's own
    /// path — the value every later step uses — so a page-built look-alike
    /// (a trailing slash, which `Path` comparison treats as the same file)
    /// can never be the path that gets opened (codex round 3). A `set` for
    /// some other path leaves the user's real pick in place.
    fn take_picked_key_path(&self, instance_id: u64, page_path: &str) -> Option<PathBuf> {
        let mut picked = self.picked_key_path.lock().unwrap();
        let fresh = picked.as_ref().is_some_and(|(owner, picked, at)| {
            *owner == instance_id && picked.to_str() == Some(page_path) && at.elapsed() < PICKED_KEY_PATH_TTL
        });
        if fresh {
            picked.take().map(|(_, path, _)| path)
        } else {
            None
        }
    }
}

/// Record a new prompt request, reclaiming terminal records when full.
/// Refuses to overwrite a LIVE (active) record — the page must start a new
/// request instead of resurrecting a consumed or cancelled id (codex round
/// 8, finding 2).
#[cfg(test)]
pub fn record_pending_request(
    state: &IdentityState,
    request_id: &str,
    path: PathBuf,
    target_key_id: String,
    default_version: u64,
    call: RecordedCall,
) -> Result<(), String> {
    state.record_pending_request_for(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        request_id,
        path,
        target_key_id,
        default_version,
        call,
    )
}

/// Idle window after which a cached identity key refuses to sign
/// user-intent payloads again (re-unlock required).
pub const IDENTITY_IDLE_LOCK_SECS: u64 = 15 * 60;

/// Whether the slot's INTERACTIVE unlock has gone stale (high-risk gate,
/// issue #184 N8 as refined by the B2-a contract §4: only user unlock or
/// confirm approval refreshes this — background AUTH signatures do not).
/// On expiry the cached signing key is dropped too.
fn slot_user_unlock_expired(slot: &mut KeySlot) -> bool {
    match slot.last_user_unlock_at {
        Some(at) if at.elapsed().as_secs() > IDENTITY_IDLE_LOCK_SECS => {
            slot.signing_key = None;
            slot.last_user_unlock_at = None;
            true
        }
        _ => false,
    }
}

// ─── key-file plumbing (unchanged from the #227 single-key era) ──────────────

/// List app-specific keys before the legacy personal Ed25519 key. Pure lookup;
/// registered keys resolve their explicit path instead.
fn auto_candidate_list() -> Vec<PathBuf> {
    auto_candidate_list_for(crate::omtn_profiles::DEFAULT_PROFILE_ID)
}

/// Auto-key discovery. Desktop profiles intentionally share the user's
/// `~/.ssh` identity: the key is the person's device identity, not part of a
/// server profile's isolated state (profiles still isolate login/JWT, keys,
/// devices and settings at the omta layer). `profile_id` is kept in the
/// signature so mobile shells that mount this module can diverge later.
fn auto_candidate_list_for(_profile_id: &str) -> Vec<PathBuf> {
    let Some(home) = crate::desktop_home() else {
        return Vec::new();
    };
    let ssh_dir = home.join(".ssh");
    vec![
        ssh_dir.join("id_ed25519_omt"),
        ssh_dir.join("id_ecdsa_omt"),
        ssh_dir.join("id_ed25519"),
    ]
}

/// The file THIS auto unlock may open. A pending pin from the failed load
/// names THE file the prompt showed: it wins over re-detection — a
/// higher-priority candidate appearing while the prompt is open must not
/// swap the identity being unlocked (#227; codex round 4, finding 4). A pin
/// whose file vanished is a hard error; pins on other keys' paths are
/// ignored (per-key isolation).
#[cfg(test)]
fn auto_unlock_path(state: &IdentityState, request_id: Option<&str>) -> Result<PathBuf, String> {
    state.auto_unlock_path_for(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        request_id,
    )
}

fn find_terminal_key_for(profile_id: &str) -> Option<PathBuf> {
    if let Some(path) = auto_candidate_list_for(profile_id)
        .into_iter()
        .find(|path| path.exists())
    {
        return Some(path);
    }
    let ssh_dir = crate::desktop_home()?.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).ok()?;
    ensure_generated_key_at(
        &ssh_dir.join("id_ecdsa_omt"),
        &ssh_dir.join("id_ecdsa_omt.pub"),
    )
}

/// Publish a complete private key before a concurrent loader can see it.
fn ensure_generated_key_at(
    app_key: &std::path::Path,
    pub_path: &std::path::Path,
) -> Option<PathBuf> {
    use std::io::Write;
    if app_key.exists() {
        return Some(app_key.to_path_buf());
    }
    let private_key = PrivateKey::random(
        &mut rand_core::OsRng,
        ssh_key::Algorithm::Ecdsa {
            curve: ssh_key::EcdsaCurve::NistP384,
        },
    )
    .ok()?;
    let openssh = private_key.to_openssh(LineEnding::LF).ok()?;
    let mut staged = tempfile::Builder::new()
        .prefix(".omt-identity-")
        .tempfile_in(app_key.parent()?)
        .ok()?;
    staged.write_all(openssh.as_bytes()).ok()?;
    staged.as_file().sync_all().ok()?;
    match staged.persist_noclobber(app_key) {
        Ok(_) => {
            if let Ok(pub_str) = private_key.public_key().to_openssh() {
                if let Err(e) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(pub_path)
                    .and_then(|mut f| writeln!(f, "{pub_str}"))
                {
                    tracing::warn!("identity: failed to write the generated public key: {e}");
                }
            }
            Some(app_key.to_path_buf())
        }
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            Some(app_key.to_path_buf())
        }
        Err(e) => {
            tracing::warn!("identity: failed to publish generated key: {e}");
            None
        }
    }
}

/// Load a private key from a file, optionally decrypting with the given passphrase.
///
/// Stable error codes surfaced to omta (issue #227):
/// - `passphrase_required` — the key file is encrypted and no passphrase was
///   given. Kept byte-identical to the legacy string: old omta builds
///   classify the unlock prompt via `errMsg.includes('passphrase')`.
/// - `passphrase_invalid` — the given passphrase did not decrypt the key.
/// - `key_file_unavailable: <detail>` — the file cannot be read.
/// - `key_file_invalid: <detail>` — the file is not a parsable OpenSSH key.
///   No silent fallback to another key: omta reports the reason instead.
fn load_private_key(path: &std::path::Path, passphrase: Option<&str>) -> Result<PrivateKey, String> {
    let mut key = read_private_key(path)?;

    if key.is_encrypted() {
        match passphrase {
            // `decrypt` returns a NEW decrypted PrivateKey — keep it.
            Some(pass) => {
                key = key
                    .decrypt(pass)
                    .map_err(|_| "passphrase_invalid".to_string())?;
            }
            None => return Err("passphrase_required".to_string()),
        }
    }
    Ok(key)
}

/// Extract and validate the native signing key in canonical form.
fn extract_signing_key(key: &PrivateKey) -> Result<IdentitySigningKey, String> {
    let parsed = match key.key_data() {
        KeypairData::Ed25519(pair) => IdentitySigningKey::Ed25519(SigningKey::from(&pair.private)),
        KeypairData::Ecdsa(ssh_key::private::EcdsaKeypair::NistP384 { private, .. }) => {
            let signing = p384::ecdsa::SigningKey::from_slice(private.as_ref())
                .map_err(|_| "key_file_invalid: invalid P-384 private key")?;
            IdentitySigningKey::EcdsaP384Sha384(signing)
        }
        _ => return Err("key_file_invalid: unsupported terminal identity key".into()),
    };
    use ssh_encoding::Encode;
    let mut wire = Vec::new();
    key.public_key()
        .key_data()
        .encode(&mut wire)
        .map_err(|e| format!("key_file_invalid: {e}"))?;
    if parsed.public_key().openssh_blob() != wire {
        return Err("key_file_invalid: public key does not match private key".into());
    }
    Ok(parsed)
}

/// The binding between an explicit key file and the public key the user
/// confirmed for it (issue #227 B1; B2-a generalizes it to every explicit
/// registry entry). Shared by every publish path — cold load AND passphrase
/// unlock — so no route can cache an unconfirmed key. The confirmed values
/// come from the registry entry being resolved, never from a re-read of the
/// config (the entry IS the confirmation).
///
/// The comparison is on the KEY (keyId = hash of the SSH wire blob), not on
/// the rendered `ssh-ed25519 AAAA ...` line: an encrypted OpenSSH file
/// exposes its public key WITHOUT the comment while the decrypted key
/// carries it, so a string compare rejects the key's own successful unlock.
/// A comment-only edit is not an identity change (same ruling as the B2-a
/// omta slice); a key change is.
fn check_entry_binding(
    confirmed_path: &str,
    path: &std::path::Path,
    confirmed_pubkey: &str,
    pubkey_ssh: &str,
) -> Result<(), String> {
    if std::path::Path::new(confirmed_path) != path {
        return Ok(());
    }
    let confirmed = ssh_key::PublicKey::from_openssh(confirmed_pubkey)
        .map_err(|e| format!("key_file_invalid: failed to parse confirmed public key: {e}"))?;
    let live = ssh_key::PublicKey::from_openssh(pubkey_ssh)
        .map_err(|e| format!("key_file_invalid: failed to parse public key: {e}"))?;
    // Full-key comparison — the keyId is an index, never the identity
    // (contract §1.1; codex review round 2).
    if !identity_registry::same_public_key(&confirmed, &live) {
        return Err(format!(
            "identity_key_changed: the custom key file {} no longer holds the confirmed public key — re-confirm it in Settings",
            path.display()
        ));
    }
    Ok(())
}

// ─── resolution (registry + compat guard) ─────────────────────────────────────

/// Read the registry store STRICTLY, running the legacy migration first when
/// needed (contract §3: migration precedes every entry point — pubkey, sign,
/// unlock, key info — and precedes any auto-generation). Errors propagate: a
/// corrupt config, a drifted or missing custom key file refuses to migrate
/// and surfaces the same error class the single-key path would have produced;
/// nothing is written on failure. A corrupt config is NEVER treated as "no
/// identity" — that would fall through to auto-detect and generate a
/// replacement identity, which §3 forbids.
fn current_store() -> Result<RegistryStore, String> {
    current_store_for(crate::omtn_profiles::DEFAULT_PROFILE_ID)
}

fn current_store_for(profile_id: &str) -> Result<RegistryStore, String> {
    let _guard = crate::omta_config_write_lock();
    store_snapshot_assuming_lock_for(profile_id)
}

/// [`current_store`] without taking the config write lock — for sections that
/// ALREADY hold it (the lock is not reentrant). Same strictness: corrupt
/// config → error, migration first, invariants validated.
#[cfg(test)]
fn store_snapshot_assuming_lock() -> Result<RegistryStore, String> {
    store_snapshot_assuming_lock_for(crate::omtn_profiles::DEFAULT_PROFILE_ID)
}

fn store_snapshot_assuming_lock_for(profile_id: &str) -> Result<RegistryStore, String> {
    snapshot_with_migration_assuming_lock_for(profile_id, false).map(|(_, store)| store)
}

/// The RECOVERY view for the explicit custom-key flows: a file-level legacy
/// failure (missing/unparsable/drifted) does NOT block these — they are
/// exactly the operations that repair or remove such a config. Normal reads
/// (`store_snapshot_assuming_lock`) surface the file error instead of ever
/// falling through to auto-detect. Returns the (possibly migrated) config
/// alongside the store so a prepare can pin the legacy pair it showed.
fn snapshot_with_migration_assuming_lock_for(
    profile_id: &str,
    recovery: bool,
) -> Result<(serde_json::Value, RegistryStore), String> {
    let mut cfg = identity_registry::read_config_strict_for(profile_id)?
        .unwrap_or_else(|| serde_json::json!({}));
    match migrate_legacy_custom_key(&mut cfg)? {
        identity_registry::MigrationOutcome::Migrated { .. } => {
            crate::write_config_for_profile(profile_id, &cfg)?;
            tracing::info!("identity: migrated legacy custom key into the registry");
        }
        identity_registry::MigrationOutcome::LegacyUnavailable { reason } => {
            if !recovery {
                // Contract §3: report and hold — never fall through to the
                // auto key (which might not even be the same file).
                return Err(reason);
            }
            tracing::warn!("identity: recovery view continues over an unmigrated legacy pair");
        }
        _ => {}
    }
    let cfg = identity_registry::read_config_strict_for(profile_id)?
        .unwrap_or_else(|| serde_json::json!({}));
    let store = identity_registry::read_store(&cfg)?;
    identity_registry::validate_invariants(&store)?;
    Ok((cfg, store))
}

// ─── load & publish ───────────────────────────────────────────────────────────

/// Resolve + load with the retry ring: the target is re-resolved on every
/// attempt, so a config write landing mid-load re-resolves against the NEW
/// config instead of replaying the stale target (codex B2-a review: the
/// previous loop reused the pre-resolved target).
#[cfg(test)]
fn resolve_and_load(
    state: &IdentityState,
    key_ref: Option<&KeyRefParams>,
) -> Result<(TargetKey, String, String), Box<LoadFailure>> {
    resolve_and_load_for(
        state,
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        key_ref,
    )
}

fn resolve_and_load_for(
    state: &IdentityState,
    profile_id: &str,
    key_ref: Option<&KeyRefParams>,
) -> Result<(TargetKey, String, String), Box<LoadFailure>> {
    let mut last: Option<LoadFailure> = None;
    for _ in 0..3 {
        let gen = crate::config_write_generation();
        // ONE snapshot: the target, its default version and the call context
        // are sampled together, so a failure record can never be attached to
        // a newer world (codex round 11, finding 1). current_store (not the
        // assuming-lock variant): this path does NOT hold the config write
        // lock, and the helper migrates+persists on first sight of a legacy
        // pair — that must be serialized (codex round 12, finding 1).
        let store = current_store_for(profile_id).map_err(|e| LoadFailure {
            error: e,
            path: PathBuf::new(),
            target_key_id: String::new(),
            default_version: 0,
            call: RecordedCall::LegacyImplicit,
        })?;
        let default_version = store.default_version;
        let failed_call = || match key_ref {
            Some(kr) if kr.global => RecordedCall::Global {
                pinned_key_id: None,
            },
            Some(kr) => RecordedCall::Device {
                scope: kr.scope.clone().unwrap_or_default(),
                device: kr.device_id.clone().unwrap_or_default(),
                effective_version: identity_registry::effective_version(
                    &store,
                    kr.scope.as_deref().unwrap_or_default(),
                    kr.device_id.as_deref().unwrap_or_default(),
                ),
            },
            None => RecordedCall::LegacyImplicit,
        };
        let target = resolve_target_with(&store, key_ref).map_err(|error| LoadFailure {
            error,
            path: PathBuf::new(),
            target_key_id: String::new(),
            default_version,
            call: failed_call(),
        })?;
        match ensure_loaded_once_for(state, profile_id, &target) {
            Ok((id, pubkey)) => return Ok((target, id, pubkey)),
            Err(fail) => {
                last = Some(LoadFailure {
                    default_version,
                    call: failed_call(),
                    ..*fail
                });
            }
        }
        if crate::config_write_generation() == gen {
            return Err(Box::new(last.expect("a failure was recorded")));
        }
    }
    Err(Box::new(last.unwrap_or(LoadFailure {
        error: "identity configuration kept changing during load; retry".to_string(),
        path: PathBuf::new(),
        target_key_id: String::new(),
        default_version: 0,
        call: RecordedCall::LegacyImplicit,
    })))
}

/// Encrypted keys fail in [`ensure_loaded_once`] with `passphrase_required`
/// and pin [`IdentityState::pending_path`] — unlock plus the key-info query
/// then refer to the same file the prompt names (issue #227).
/// Failure of a load ATTEMPT, carrying the exact file and target of the
/// final try — the command layer records the prompt request from THESE, so
/// the record can never name a different file than the one that failed
/// (codex round 10, finding 3).
#[derive(Debug)]
pub struct LoadFailure {
    pub error: String,
    pub path: PathBuf,
    pub target_key_id: String,
    /// The default version of the store snapshot the target was resolved
    /// from — sampled ONCE with the target, never re-read after the failure
    /// (codex round 11, finding 1).
    pub default_version: u64,
    /// The call context of that same snapshot.
    pub call: RecordedCall,
}

#[cfg(test)]
fn ensure_loaded_once(
    state: &IdentityState,
    target: &TargetKey,
) -> Result<(String, String), Box<LoadFailure>> {
    ensure_loaded_once_for(
        state,
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        target,
    )
}

fn ensure_loaded_once_for(
    state: &IdentityState,
    profile_id: &str,
    target: &TargetKey,
) -> Result<(String, String), Box<LoadFailure>> {
    let (path, target_key_id) = match target {
        TargetKey::Auto => {
            // Historical auto path — the ONLY place a key may be generated.
            let path = find_terminal_key_for(profile_id).ok_or_else(|| {
                Box::new(LoadFailure {
                    error: "no terminal identity key is available for this profile".to_string(),
                    path: PathBuf::new(),
                    target_key_id: String::new(),
                    default_version: 0,
                    call: RecordedCall::LegacyImplicit,
                })
            })?;
            (path, String::new())
        }
        TargetKey::Registered(entry) => match &entry.path {
            Some(path) => (PathBuf::from(path), entry.key_id.clone()),
            None => {
                // Auto-marker entry (contract §3): the detection order picks
                // the file at load time — semantics preserved, never frozen
                // to a concrete path. No confirmed-pubkey enforcement.
                let path = find_terminal_key_for(profile_id).ok_or_else(|| {
                    Box::new(LoadFailure {
                        error: "no terminal identity key is available for this profile".to_string(),
                        path: PathBuf::new(),
                        target_key_id: entry.key_id.clone(),
                        default_version: 0,
                        call: RecordedCall::LegacyImplicit,
                    })
                })?;
                (path, entry.key_id.clone())
            }
        },
    };
    state.load_and_publish_for(
        profile_id,
        &path,
        match target {
            TargetKey::Registered(entry) => Some(entry),
            TargetKey::Auto => None,
        },
    )
    .map_err(|error| {
        Box::new(LoadFailure {
            error,
            path,
            target_key_id,
            default_version: 0,
            call: RecordedCall::LegacyImplicit,
        })
    })
}

/// Cache key for an unlocked slot. The legacy `"default"` profile keeps the
/// bare keyId (so existing tests and on-disk semantics are untouched); every
/// other profile is namespaced, because unlock state is per-profile: a key
/// unlocked for server A must not authorize a signature in server B just
/// because the same key FILE was registered in both.
fn slot_key(profile_id: &str, key_id: &str) -> String {
    if profile_id == crate::omtn_profiles::DEFAULT_PROFILE_ID {
        key_id.to_string()
    } else {
        format!("{profile_id}\u{0}{key_id}")
    }
}

fn slot_belongs_to(id: &str, profile_id: &str) -> bool {
    if profile_id == crate::omtn_profiles::DEFAULT_PROFILE_ID {
        !id.contains('\u{0}')
    } else {
        id.starts_with(profile_id) && id.as_bytes().get(profile_id.len()) == Some(&0)
    }
}

fn slot_key_id(id: &str) -> &str {
    id.rsplit('\u{0}').next().unwrap_or(id)
}

#[cfg(test)]
fn load_and_publish(
    state: &IdentityState,
    path: &std::path::Path,
    entry: Option<&IdentityKeyEntry>,
) -> Result<(String, String), String> {
    state.load_and_publish_for(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        path,
        entry,
    )
}

// ─── Tauri commands ───────────────────────────────────────────────────────────

/// A nameless pubkey line (no SSH comment) gets the platform device name
/// appended as the comment — the authorize popup, setup wizard and
/// authorized_keys entry all read this line, and a fresh key has no stored
/// comment. An explicit comment (stored on the key or in the registry
/// entry) stays.
pub(crate) fn pubkey_with_default_comment(line: String) -> String {
    pubkey_with_default_comment_impl(line, crate::omtn_device_name::device_display_name())
}

/// Injectable twin for tests (parallel-safe, no global state).
fn pubkey_with_default_comment_impl(line: String, default: Option<String>) -> String {
    if line.split_whitespace().count() > 2 {
        return line; // already carries a comment
    }
    match default {
        Some(name) => format!("{line} {name}"),
        None => line,
    }
}

fn identity_profile_id(window: &tauri::WebviewWindow, requested: Option<&str>) -> Result<String, String> {
    match requested {
        Some(profile_id) => Ok(crate::workspace_profile_or_owner(window, profile_id)?.id),
        None => Ok(crate::require_window_profile(window)?.id),
    }
}

pub(crate) fn local_device_key(state: &IdentityState, profile: &str) -> Result<String, String> {
    resolve_and_load_for(state, profile, None)
        .map(|(_, _, public_key)| public_key)
        .map_err(|failure| failure.error)
}

/// Returns the SSH public key string ("ssh-ed25519 AAAA...") for the identity key.
#[tauri::command]
pub fn get_identity_pubkey_ssh(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    key_path: Option<String>,
    key_ref: Option<KeyRefParams>,
    request_id: Option<String>,
) -> Result<String, String> {
    if key_path.is_some() {
        return Err("key_path is not accepted from renderer commands".to_string());
    }
    let profile_id = identity_profile_id(&window, key_ref.as_ref().and_then(|key| key.profile_id.as_deref()))?;
    match resolve_and_load_for(&state, &profile_id, key_ref.as_ref()) {
        Ok((_, _, pubkey)) => Ok(pubkey_with_default_comment(pubkey)),
        Err(fail) => {
            // A passphrase prompt is the ONLY case that opens a request. The
            // record carries the EXACT file, target, version and call
            // context sampled WITH the failed attempt — nothing is re-read
            // or re-detected afterwards (codex round 11, finding 1).
            let rid = request_id.as_deref();
            if let (Some(rid), true) = (rid, fail.error.starts_with("passphrase_required")) {
                if !fail.path.as_os_str().is_empty() {
                    state.record_pending_request_for(
                        &profile_id,
                        rid,
                        fail.path.clone(),
                        fail.target_key_id.clone(),
                        fail.default_version,
                        fail.call.clone(),
                    )
                    .map_err(|e2| format!("{}; {e2}", fail.error))?;
                }
            } else if let Some(rid) = rid {
                state.discard_failed_request(&profile_id, rid);
            }
            Err(fail.error)
        }
    }
}

/// The page cancelled a passphrase prompt (user pressed cancel): release
/// the auto-identity pins so a later attempt re-detects fresh. Fire from
/// the injected shell bridge's cancel path — without this a cancelled
/// prompt would leave the multi-pin refusal state permanently stuck.
#[tauri::command]
pub fn identity_unlock_cancel(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    request_id: String,
    key_ref: Option<KeyRefParams>,
) -> Result<(), String> {
    let profile_id = identity_profile_id(&window, key_ref.as_ref().and_then(|key| key.profile_id.as_deref()))?;
    state.cancel_unlock(&profile_id, &request_id);
    Ok(())
}

/// The effective version a call's device observes right now: the per-device
/// effective version for device-scoped calls, the global default version for
/// context-free/global ones. Used to pin the world across the confirm gate.
fn effective_version_for(store: &RegistryStore, key_ref: Option<&KeyRefParams>) -> Option<u64> {
    match key_ref {
        Some(kr) if !kr.global => {
            let scope = kr.scope.as_deref().unwrap_or_default();
            let device = kr.device_id.as_deref().unwrap_or_default();
            Some(identity_registry::effective_version(store, scope, device))
        }
        _ => Some(store.default_version),
    }
}

/// The keyId a target resolves to (empty string = pure-auto).
fn target_key_id(target: &TargetKey) -> String {
    match target {
        TargetKey::Registered(entry) => entry.key_id.clone(),
        TargetKey::Auto => String::new(),
    }
}

/// Signs raw bytes with the local Ed25519 identity key.
/// Returns a 64-byte raw Ed25519 signature.
///
/// Authorize-pubkey intents (canonical domain tag — see
/// `omt_common::identity_sign_gate`) must pass the native sensitive-confirm
/// gate first AND present a fresh INTERACTIVE unlock (contract §4: the
/// automatic E2E protocol path never refreshes the high-risk stamp); they
/// are the #178 trust-anchor class. Rename intents sign directly (product
/// decision 2026-09-04: the confirmation window cost more than it
/// protected; omta is trusted as an OTA-verified bundle and the omta-level
/// gesture red line still pins which page paths submit renames). The
/// automatic E2E protocol (AUTH challenge, rekey) carries no domain tag and
/// signs directly.
#[tauri::command]
pub async fn sign_with_identity(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    app: tauri::AppHandle,
    data: Vec<u8>,
    key_path: Option<String>,
    key_ref: Option<KeyRefParams>,
) -> Result<Vec<u8>, String> {
    if key_path.is_some() {
        return Err("key_path is not accepted from renderer commands".to_string());
    }
    let profile_id = identity_profile_id(&window, key_ref.as_ref().and_then(|key| key.profile_id.as_deref()))?;
    let authorize_intent =
        omt_common::identity_sign_gate::is_authorize_pubkey_intent_message(&data);
    // What the gate approval implicitly pinned: the resolved identity (keyId
    // AND full public key AND the effective version — for global/Auto too).
    // A default A→B→A or an auto-candidate swap during the gate must abort
    // the sign even when the keyId happens to round-trip (codex review
    // round 2, finding 5).
    let pre_gate = if authorize_intent {
        let (target, key_id, pubkey, version) = {
            let store = current_store_for(&profile_id)?;
            let target = resolve_target_with(&store, key_ref.as_ref())?;
            let key_id = target_key_id(&target);
            // The EFFECTIVE version at gate time — not the pinned snapshot
            // value (comparing the snapshot to itself proves nothing).
            let version = effective_version_for(&store, key_ref.as_ref());
            let pubkey = match &target {
                TargetKey::Registered(entry) => entry.pubkey_ssh.clone(),
                TargetKey::Auto => {
                    // The pure-auto identity: pin the live candidate's
                    // public key (readable without any passphrase). Pure
                    // detection — authorize intents are not unlock requests
                    // and own no pin; the commit section binds the approval
                    // to the actually-loaded key.
                    let path = auto_candidate_list_for(&profile_id)
                        .into_iter()
                        .find(|p| p.exists())
                        .ok_or("no terminal identity key found under ~/.ssh")?;
                    pubkey_of_private_file(&path)
                        .and_then(|key| key.to_openssh().ok())
                        .ok_or("key_file_unavailable: failed to read the auto identity key")?
                }
            };
            (target, key_id, pubkey, version)
        };
        // Issue #184 N8 / contract §4: a gated intent requires a fresh
        // INTERACTIVE unlock — background AUTH signing never refreshes the
        // high-risk stamp. A stamp that was never set means the key has not
        // been user-unlocked yet: fall through to the confirm gate (or the
        // passphrase prompt on the load below); BOTH are interactions that
        // set it. A stale stamp refuses up front, like the single-key era.
        if state.user_unlock_stale_for_profile( &profile_id, &target).is_some() {
            return Err("identity locked after idle — unlock again to sign".to_string());
        }
        crate::gate_sensitive_intent_sign(&app, &data).await?;
        Some((key_id, pubkey, version))
    } else {
        None
    };

    // COMMIT SECTION — resolve, load, refresh and sign happen with NO await
    // in between and under the shared config write lock, serialized against
    // every binding/default apply. The snapshot cannot expire mid-section.
    // The store helpers that take the write lock themselves are NOT used in
    // here (the lock is not reentrant) — the assuming-lock variants instead.
    let signature = {
        let _commit_guard = crate::omta_config_write_lock();
        let store = store_snapshot_assuming_lock_for(&profile_id)?;
        let target = resolve_target_with(&store, key_ref.as_ref())?;
        if let Some((pre_key_id, pre_pubkey, pre_version)) = &pre_gate {
            let (post_key_id, post_pubkey, post_version) = match &target {
                TargetKey::Registered(entry) => (
                    entry.key_id.clone(),
                    entry.pubkey_ssh.clone(),
                    effective_version_for(&store, key_ref.as_ref()),
                ),
                // Auto has NO registry identity to diff against: its guard
                // IS the live version + the live candidate file, so read
                // them live here — copying the pre-gate value would make
                // the comparison a tautology (codex round 3, finding 4).
                // SAME version rule as the pre-gate: a device-scoped call
                // compares device-effective versions on both sides, or a
                // legal (counter > default_version) request would never
                // validate (codex round 4, finding 5).
                TargetKey::Auto => (
                    String::new(),
                    pre_pubkey.clone(),
                    effective_version_for(&store, key_ref.as_ref()),
                ),
            };
            let auto_pubkey_unchanged = !target_key_id(&target).is_empty() || {
                // Auto: the live candidate file must still hold the key
                // the approval pinned. Detection, same as the pre-gate.
                auto_candidate_list_for(&profile_id)
                    .into_iter()
                    .find(|p| p.exists())
                    .and_then(|path| pubkey_of_private_file(&path))
                    .is_some_and(|live| {
                        ssh_key::PublicKey::from_openssh(pre_pubkey)
                            .is_ok_and(|pre| identity_registry::same_public_key(&pre, &live))
                    })
            };
            if post_key_id != *pre_key_id
                || post_version != *pre_version
                || post_pubkey != *pre_pubkey
                || !auto_pubkey_unchanged
            {
                return Err(
                    "identity_binding_changed: the effective identity changed while the confirmation was open — retry"
                        .to_string(),
                );
            }
        }
        let (key_id, loaded_pubkey) = ensure_loaded_once_for(&state, &profile_id, &target).map_err(|f| f.error)?;
        // The slot may be a CACHE hit: the bytes that will actually sign are
        // the slot's, so the approval must match THOSE, not the file (the
        // file was checked above; this closes check-A-sign-B via the cache,
        // codex round 3, finding 4).
        if authorize_intent {
            if let Some(pre_pubkey) = pre_gate.as_ref().map(|(_, pre_pubkey, _)| pre_pubkey) {
                let approved = ssh_key::PublicKey::from_openssh(pre_pubkey).map_err(|e| {
                    format!("identity config corrupt: approved public key unparsable: {e}")
                })?;
                let loaded = ssh_key::PublicKey::from_openssh(&loaded_pubkey)
                    .map_err(|e| format!("key_file_invalid: loaded public key unparsable: {e}"))?;
                if !identity_registry::same_public_key(&approved, &loaded) {
                    return Err(
                        "identity_binding_changed: the loaded identity does not match the approved one — retry"
                            .to_string(),
                    );
                }
            }
        }
        state.sign_loaded(&profile_id, &key_id, &data, authorize_intent)?
    };
    Ok(signature)
}

/// True when the target key HAS an interactive unlock stamp and it is now
/// stale (the cached signing key is dropped on the way out). `None`/never-set
/// stamps are not stale — they mean "not user-unlocked yet", which the gate
/// or the unlock prompt handles.
#[cfg(test)]
fn user_unlock_stale_for(state: &IdentityState, target: &TargetKey) -> Option<()> {
    state.user_unlock_stale_for_profile(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        target,
    )
}

/// Returns the SHA-256 fingerprint of the identity key ("SHA256:...").
#[tauri::command]
pub fn get_identity_fingerprint(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    key_path: Option<String>,
    key_ref: Option<KeyRefParams>,
    request_id: Option<String>,
) -> Result<String, String> {
    if key_path.is_some() {
        return Err("key_path is not accepted from renderer commands".to_string());
    }
    let profile_id = identity_profile_id(&window, key_ref.as_ref().and_then(|key| key.profile_id.as_deref()))?;
    state.fingerprint_for_profile( &profile_id, key_ref.as_ref(), request_id.as_deref())
}

/// Core of `get_identity_fingerprint`, testable without a tauri State.
#[cfg(test)]
fn fingerprint_for(
    state: &IdentityState,
    key_ref: Option<&KeyRefParams>,
    request_id: Option<&str>,
) -> Result<String, String> {
    state.fingerprint_for_profile(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        key_ref,
        request_id,
    )
}

/// Upper bound for an identity key file read (OpenSSH private keys are a few
/// hundred bytes to ~4 KiB; anything bigger is not a key we would load).
pub(crate) const KEY_FILE_MAX_BYTES: u64 = 64 * 1024;

/// Read a private key file with a size cap and a regular-file check: FIFOs
/// (`/dev/zero`, pipes) and device nodes never block or flood memory through
/// this path (issue #16 W5-03).
///
/// Both checks run on the OPEN HANDLE, never on the path: what gets read is
/// exactly what was type-checked, so the file cannot be swapped or grown
/// between a check and the read (issue #16, codex round 1). The size is
/// enforced by the read itself (at most cap + 1 bytes), not by a sampled
/// length.
pub(crate) fn read_key_file_capped(path: &std::path::Path) -> Result<String, String> {
    let unavailable =
        |e: std::io::Error| format!("key_file_unavailable: failed to read key file: {e}");
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Opening a FIFO for reading blocks until a writer shows up; opened
        // non-blocking it returns at once and the handle's type check below
        // rejects it. Regular files ignore the flag.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(unavailable)?;
    if !file.metadata().map_err(unavailable)?.is_file() {
        return Err("key_file_invalid: not a regular file".to_string());
    }
    read_capped(file, KEY_FILE_MAX_BYTES)
}

/// Read at most `cap` bytes from `reader`; one byte more means "too large".
fn read_capped<R: std::io::Read>(reader: R, cap: u64) -> Result<String, String> {
    use std::io::Read;
    // Leave room for a typical OpenSSH key, without reserving the full
    // 64 KiB limit on every read. The Take below enforces the same limit.
    let mut bytes = Vec::with_capacity((cap + 1).min(4096) as usize);
    reader
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("key_file_unavailable: failed to read key file: {e}"))?;
    if bytes.len() as u64 > cap {
        return Err("key_file_invalid: key file is too large".to_string());
    }
    String::from_utf8(bytes)
        .map_err(|_| "key_file_invalid: key file is not valid UTF-8".to_string())
}

/// Parse without decrypting. Lookups, prompts and signing all enforce the
/// same file type and size limits as the original picker.
fn read_private_key(path: &std::path::Path) -> Result<PrivateKey, String> {
    let pem = read_key_file_capped(path)?;
    PrivateKey::from_openssh(pem.as_str())
        .map_err(|e| format!("key_file_invalid: failed to parse key: {e}"))
}

/// The legacy-pair migration with THIS shell's bounded key-file read (see
/// `identity_registry::migrate_legacy_custom_key_with`; codex round 2).
fn migrate_legacy_custom_key(
    cfg: &mut serde_json::Value,
) -> Result<identity_registry::MigrationOutcome, String> {
    identity_registry::migrate_legacy_custom_key_with(cfg, read_key_file_capped)
}

/// The key material of an OpenSSH public key line (`ssh-ed25519 <base64>
/// [comment]`), or `None` when the line does not parse. The comment is not
/// part of the key.
pub(crate) fn parse_pubkey_material(line: &str) -> Option<ssh_key::PublicKey> {
    ssh_key::PublicKey::from_openssh(line.trim()).ok()
}

/// Same key material as `own` (comment-insensitive, contract §1.1 "索引非身份").
pub(crate) fn is_own_pubkey(candidate: &ssh_key::PublicKey, own: &ssh_key::PublicKey) -> bool {
    identity_registry::same_public_key(own, candidate)
}

/// The public key embedded in the private key file at `path`, if it is a
/// regular file that parses. Works on encrypted keys too (the public half of
/// an OpenSSH private key is cleartext) and never generates, unlocks or
/// writes anything.
fn pubkey_of_private_file(path: &std::path::Path) -> Option<ssh_key::PublicKey> {
    Some(read_private_key(path).ok()?.public_key().clone())
}


/// issue #16 W5-02: is `candidate` — the pubkey line a page wants written to
/// a remote `authorized_keys` — the app's GLOBAL identity key?
///
/// The new-device wizard fetches exactly that key (`keyRef: {global: true}`),
/// so it is the only key that may pass as the normal, un-wrapped case. Any
/// other key gets the caller's stricter wording even when its private half
/// lives on this machine too — another registered key, a second key file in
/// `~/.ssh`, a device-bound key (codex round 1: an earlier "any local key"
/// rule let those through without the warning).
///
/// The comparison is on key material only; omta appends the client name as
/// the comment. Anything unknown about the global identity — an unparsable
/// line, a corrupt config, a missing key file — answers `false` as well.
/// This can only decide HOW the user is warned, never approve anything by
/// itself.
pub(crate) fn is_own_identity_pubkey(state: &IdentityState, candidate: &str) -> bool {
    let Some(candidate) = parse_pubkey_material(candidate) else {
        return false;
    };
    state.global_identity_pubkey().is_ok_and(|own| is_own_pubkey(&candidate, &own))
}

/// Best-effort context about the identity key file, for the unlock prompt
/// (issue #227). Read-only: never prompts, never signs, and succeeds while
/// the key is locked — describing the locked key is the point. omta degrades
/// to a pathless prompt copy on omtn builds without this command, so it is
/// deliberately NOT gated by OMTN_CONTRACT (same rule as export_identity_private_jwk).
#[derive(serde::Serialize)]
pub struct IdentityKeyInfo {
    /// Absolute path of the selected identity key file.
    pub path: String,
    /// The file parses as an OpenSSH key and is passphrase-encrypted.
    pub encrypted: bool,
    /// The file exists and parses as an OpenSSH key.
    pub available: bool,
    /// #227 B1: `"custom"` when a native-registered key file wins the
    /// resolution, `"auto"` for the historical ~/.ssh detection. Additive —
    /// old omta ignores unknown fields.
    #[serde(default)]
    pub source: String,
    /// #227 B1: the public key the custom file was CONFIRMED to hold. A
    /// file whose live public key diverges from this stops signing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_pubkey_ssh: Option<String>,
}

fn identity_key_info_at(path: &std::path::Path) -> IdentityKeyInfo {
    let key = read_private_key(path).ok();
    IdentityKeyInfo {
        path: path.display().to_string(),
        encrypted: key.as_ref().is_some_and(PrivateKey::is_encrypted),
        available: key.is_some(),
        source: String::new(),
        confirmed_pubkey_ssh: None,
    }
}

/// Reports which key file the app would use, and whether it is encrypted.
/// Read-only by contract — describing a key is not using it, so the compat
/// guard does not apply here (the unlock prompt must be able to name the
/// file even while a binding exists; the guarded operation is the unlock).
#[tauri::command]
pub fn get_identity_key_info(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    key_id: Option<String>,
    key_ref: Option<KeyRefParams>,
    request_id: Option<String>,
) -> Result<IdentityKeyInfo, String> {
    let profile_id = identity_profile_id(&window, key_ref.as_ref().and_then(|key| key.profile_id.as_deref()))?;
    let store = current_store_for(&profile_id)?;
    // A live prompt record owns the description: the prompt must describe
    // the file its request will unlock (codex round 8, finding 4).
    if let Some(rid) = request_id.as_deref() {
        let record = state.pending_unlocks.lock().unwrap().get(rid).cloned();
        if let Some(req) =
            record.filter(|r| !r.cancelled && !r.finished && r.profile_id == profile_id)
        {
            let mut info = identity_key_info_at(&req.path);
            info.source = if req.target_key_id.is_empty() {
                "auto"
            } else {
                "custom"
            }
            .to_string();
            info.confirmed_pubkey_ssh = store
                .keys
                .iter()
                .find(|k| k.key_id == req.target_key_id)
                .map(|e| e.pubkey_ssh.clone());
            return Ok(info);
        }
    }
    let target = resolve_key_info_target(&store, key_id.as_deref(), key_ref.as_ref())?;
    // Descriptive query: DETECT only, never generate a key file (round 10,
    // finding 3). A live prompt record still decides what the prompt names.
    let detect_existing = || {
        auto_candidate_list_for(&profile_id)
            .into_iter()
            .find(|p| p.exists())
            .ok_or_else(|| {
                "key_file_unavailable: no terminal identity key found under ~/.ssh".to_string()
            })
    };
    let record = request_id
        .as_deref()
        .and_then(|rid| state.pending_unlocks.lock().unwrap().get(rid).cloned())
        .filter(|r| r.profile_id == profile_id);
    let (path, source) = match &record {
        Some(req) => (
            Some(req.path.clone()),
            if req.target_key_id.is_empty() {
                "auto"
            } else {
                "custom"
            },
        ),
        None => match &target {
            TargetKey::Registered(entry) => match &entry.path {
                Some(path) => (Some(PathBuf::from(path)), "custom"),
                None => (Some(detect_existing()?), "auto"),
            },
            TargetKey::Auto => (Some(detect_existing()?), "auto"),
        },
    };
    let Some(path) = path else {
        return Err("no terminal identity key found under ~/.ssh".to_string());
    };
    let mut info = identity_key_info_at(&path);
    info.source = source.to_string();
    if let TargetKey::Registered(entry) = &target {
        info.confirmed_pubkey_ssh = Some(entry.pubkey_ssh.clone());
    }
    Ok(info)
}

/// The target [`get_identity_key_info`] describes: EXACTLY what an unlock
/// with these parameters would open — the prompt must name the key the
/// unlock will actually load (codex round 6, finding 3).
fn resolve_key_info_target(
    store: &RegistryStore,
    key_id: Option<&str>,
    key_ref: Option<&KeyRefParams>,
) -> Result<TargetKey, String> {
    if let Some(kr) = key_ref.filter(|kr| !kr.global) {
        return resolve_target_with(store, Some(kr));
    }
    if let Some(id) = key_id {
        return store
            .keys
            .iter()
            .find(|k| k.key_id == id)
            .cloned()
            .map(TargetKey::Registered)
            .ok_or("identity_key_not_found".to_string());
    }
    resolve_implicit_target(store)
}

/// Decrypts a passphrase-protected key and caches it in its slot.
/// Returns the SSH public key string on success.
///
/// `key_id` selects the key when several are registered (new pages);
/// `key_ref` carries the device snapshot so an unlock for a BOUND key is
/// validated like any other operation (`identity_binding_changed` when the
/// binding moved while the prompt was open). Without either, the implicit
/// single key is unlocked — refused with `identity_context_required` while
/// device bindings exist, exactly like the other context-free calls
/// (publishing an unlocked key is not a read-only operation). When a failed
/// load pinned a pending path (issue #227), THAT file is what a
/// context-free unlock opens.
///
/// Wrong passphrase → `passphrase_invalid`; unreadable/unparsable file →
/// `key_file_unavailable/invalid: <detail>`.
#[tauri::command]
pub fn unlock_identity(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    passphrase: String,
    key_id: Option<String>,
    key_ref: Option<KeyRefParams>,
    request_id: Option<String>,
) -> Result<String, String> {
    let profile_id = identity_profile_id(&window, key_ref.as_ref().and_then(|key| key.profile_id.as_deref()))?;
    unlock_identity_inner_for(&state, &profile_id, passphrase, key_id, key_ref, request_id)
}

/// The testable core of `unlock_identity` (the tauri `State` wrapper is not
/// constructible in unit tests).
fn unlock_identity_inner_for(
    state: &IdentityState,
    profile_id: &str,
    passphrase: String,
    key_id: Option<String>,
    key_ref: Option<KeyRefParams>,
    request_id: Option<String>,
) -> Result<String, String> {
    // Sample the generation BEFORE resolution: resolution, load and publish
    // must observe one committed config (a binding/key change during the
    // passphrase decrypt aborts the publish).
    let gen = crate::config_write_generation();
    let store = current_store_for(profile_id)?;
    // NOTE: the live-record requirement is enforced inside unlock_target
    // (entry fast-fail + authoritative commit re-check). The resolution
    // below is for the GUARD only; a record-carrying call is re-checked
    // against the record's own call context at commit.
    // ONE dispatch rule: a keyRef is validated FIRST (snapshot semantics are
    // identical across commands); an explicit keyId must agree with what the
    // keyRef resolves to. Only a truly context-free call hits the legacy
    // guard — and `{global:true}` means the default identity explicitly, so
    // it skips the guard exactly like the global pubkey/sign reads. A
    // prompt-record call re-resolves for the GUARD only; its path, confirmed
    // binding and commit re-check come from the record.
    let target = if key_ref.as_ref().is_some_and(|kr| kr.global) {
        let resolved = resolve_implicit_target(&store)?;
        // A global call that ALSO names a keyId must name the default —
        // otherwise the caller's words and the resolution disagree.
        if let (TargetKey::Registered(entry), Some(pinned)) = (&resolved, key_id.as_deref()) {
            if entry.key_id != pinned {
                return Err("identity_binding_changed".to_string());
            }
        }
        resolved
    } else if let Some(kr) = key_ref.as_ref() {
        let resolved = resolve_target_with(&store, Some(kr))?;
        if let (TargetKey::Registered(entry), Some(pinned)) = (&resolved, key_id.as_deref()) {
            if entry.key_id != pinned {
                return Err("identity_binding_changed".to_string());
            }
        }
        resolved
    } else if let Some(id) = &key_id {
        // A bare keyId (no snapshot): must name a registered entry.
        let entry = store
            .keys
            .iter()
            .find(|k| &k.key_id == id)
            .cloned()
            .ok_or("identity_key_not_found")?;
        TargetKey::Registered(entry)
    } else {
        // Legacy unlock: the implicit single key. Same guard as the other
        // context-free calls — but get_identity_key_info stays unguarded so
        // the prompt can still NAME the file.
        if !store.bindings.is_empty() {
            return Err(
                "identity_context_required: this page has no device context while a per-device key binding exists — update the app page to continue"
                    .to_string(),
            );
        }
        resolve_implicit_target(&store)?
    };
    let call = if request_id.is_some() {
        // The record re-check below supersedes the call-shape re-checks:
        // comparing a re-resolution against the record's own world would
        // let the two pass for DIFFERENT identities (round 9, finding 2).
        UnlockCall::RecordChecked
    } else if key_ref.as_ref().is_some_and(|kr| kr.global) {
        UnlockCall::Global {
            pinned_key_id: key_id.as_deref(),
            default_version: store.default_version,
        }
    } else if let Some(kr) = key_ref.as_ref() {
        UnlockCall::Snapshot(kr)
    } else if key_id.is_some() {
        UnlockCall::BareKeyId
    } else {
        UnlockCall::LegacyImplicit {
            default_version: store.default_version,
        }
    };
    state.unlock_target_for( profile_id, passphrase, &target, call, request_id.as_deref(), gen)
}

/// The testable core of the unlock: load the target's file with the
/// passphrase OUTSIDE the lock (slow KDF), then re-validate against the
/// CURRENT config and publish inside the config write lock — the publish
/// can never land on a world the resolution no longer vouches for (codex
/// review round 2: generation checks alone are not an atomic boundary).
/// Refreshes BOTH stamps (an interactive unlock is the §4 interaction).
#[cfg(test)]
fn unlock_target(
    state: &IdentityState,
    passphrase: String,
    target: &TargetKey,
    call: UnlockCall<'_>,
    request_id: Option<&str>,
    gen: u64,
) -> Result<String, String> {
    state.unlock_target_for(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        passphrase,
        target,
        call,
        request_id,
        gen,
    )
}

// ─── registry view & binding management (B2-a) ────────────────────────────────

/// The full registry view for omta (contract §1.2 shapes, camelCase).
#[tauri::command]
pub fn identity_key_registry(
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
    profile_id: Option<String>,
) -> Result<RegistryView, String> {
    let profile_id = identity_profile_id(&window, profile_id.as_deref())?;
    registry_view_for(&state, &profile_id)
}

fn build_registry_view_for(
    store: &RegistryStore,
    state: &IdentityState,
    profile_id: &str,
) -> RegistryView {
    let unlocked = state.unlocked_keys(store, profile_id);
    shared::registry_view(store, |entry| shared::KeyStatus {
        source: if entry.path.is_some() {
            "explicit"
        } else {
            "auto"
        },
        encrypted: entry
            .path
            .as_deref()
            .and_then(|path| read_private_key(std::path::Path::new(path)).ok())
            .is_some_and(|key| key.is_encrypted()),
        unlocked: unlocked.contains(&entry.key_id),
    })
}

/// The confirm surface fields shared by every binding mutation. The user
/// must see the COMPLETE old→new transition: which key the device uses now,
/// which key it will use, and (for a clear) which key it falls back to.
fn binding_change_fields(
    scope: &str,
    device_id: &str,
    target: Option<&IdentityKeyEntry>,
    old: Option<&IdentityKeyEntry>,
    follow_target: Option<&IdentityKeyEntry>,
    had_explicit_binding: bool,
) -> Vec<crate::omtn_confirm::ConfirmField> {
    let mut fields = vec![
        crate::omtn_confirm::ConfirmField {
            label: "nc_binding_scope".to_string(),
            value: scope.to_string(),
            value_is_key: false,
        },
        crate::omtn_confirm::ConfirmField {
            label: "nc_binding_device".to_string(),
            value: device_id.to_string(),
            value_is_key: false,
        },
    ];
    if let Some(old_entry) = old {
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_current_key".to_string(),
            value: old_entry.pubkey_ssh.clone(),
            value_is_key: false,
        });
    }
    if let Some(entry) = target {
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_target_key".to_string(),
            value: entry.pubkey_ssh.clone(),
            value_is_key: false,
        });
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_change".to_string(),
            value: if had_explicit_binding {
                "nc_binding_change_replace".to_string()
            } else {
                "nc_binding_change_new".to_string()
            },
            value_is_key: true,
        });
    } else if let Some(next) = follow_target {
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_follow_key".to_string(),
            value: next.pubkey_ssh.clone(),
            value_is_key: false,
        });
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_change".to_string(),
            value: "nc_binding_change_clear".to_string(),
            value_is_key: true,
        });
    } else {
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_change".to_string(),
            value: "nc_binding_change_none".to_string(),
            value_is_key: true,
        });
    }
    fields
}

/// Drive the native confirm window for a binding mutation (single-use token;
/// the invoking page never sees it). The apply happens in the resolve path —
/// NOT here — so an apply failure surfaces to the parked command, carrying
/// the STRUCTURED apply error when there is one (state moved during the
/// confirmation) instead of a bare "declined".
async fn run_binding_confirm(
    app: &tauri::AppHandle,
    fields: Vec<crate::omtn_confirm::ConfirmField>,
    payload: serde_json::Value,
) -> Result<(), String> {
    let token = crate::confirm_store().prepare_forced(
        crate::omtn_confirm::ConfirmRequest {
            kind: "identity-device-binding-change".to_string(),
            title: "nc_binding_title".to_string(),
            message: "nc_binding_message".to_string(),
            fields,
        },
        payload,
    )?;
    let rx = crate::confirm_store().attach_waiter(&token)?;
    crate::set_active_confirm_token(Some(token.clone()));
    crate::open_sensitive_confirm_window(app, &token)?;
    // The apply's structured error travels in-channel (Ok(Err) arm of the
    // shared waiter), so an approved-but-refused change surfaces
    // identity_binding_changed etc. instead of a generic decline.
    crate::wait_for_confirm_decision(app, rx, "binding change declined").await
}

/// HOW an unlock was resolved — the commit section must re-check THE SAME
/// resolution, not a nearest-guess (codex review round 3, finding 3).
#[derive(Clone, Copy, Debug)]
enum UnlockCall<'a> {
    /// A device snapshot (non-global keyRef): re-resolve the snapshot.
    Snapshot(&'a KeyRefParams),
    /// `{global:true}`: the default identity; an explicit keyId must agree.
    /// Carries the default version captured at dispatch so a default
    /// A→B→A during the passphrase decrypt fails the publish (codex round
    /// 4, finding 3).
    Global {
        pinned_key_id: Option<&'a str>,
        default_version: u64,
    },
    /// A bare keyId, no snapshot: the named entry must survive unchanged.
    BareKeyId,
    /// The call carries a live prompt record; the record re-check in the
    /// commit section is authoritative (no separate call-shape re-check —
    /// two independent checks could pass for different identities, codex
    /// round 9 finding 2).
    RecordChecked,
    /// Legacy context-free implicit unlock (bindings-empty guard applies);
    /// same default-version pin as Global.
    LegacyImplicit { default_version: u64 },
}

/// The bound key an approval saw (explicit binding only — `None` = unbound),
/// persisted in the payload so the apply can check the EXPLICIT state and
/// the EFFECTIVE identity separately.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct OldBinding {
    key_id: String,
    version: u64,
}

#[cfg(test)]
fn with_test_home<T>(home: &std::path::Path, test: impl FnOnce() -> T) -> T {
    // Desktop config uses XDG_CONFIG_HOME ahead of HOME on Linux.
    temp_env::with_vars(
        [("HOME", Some(home.as_os_str())), ("XDG_CONFIG_HOME", None)],
        test,
    )
}

#[cfg(unix)]
#[test]
fn auto_pins_are_request_scoped() {
    let home = tempfile::TempDir::new().unwrap();
    let ssh = home.path().join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let low = ssh.join("id_ed25519"); // lower-priority candidate
    std::fs::write(&low, b"x").unwrap();
    let high = ssh.join("id_ed25519_omt");
    std::fs::write(&high, b"x").unwrap();
    let state = IdentityState::default();

    with_test_home(home.path(), || {
        // R1's failed load recorded the LOWER candidate as ITS prompt file.
        record_pending_request(
            &state,
            "r1",
            low.clone(),
            String::new(),
            0,
            RecordedCall::LegacyImplicit,
        )
        .unwrap();

        // R1's unlock opens ITS record's file even though detection would
        // rank the higher candidate first — the prompt named THIS file.
        assert_eq!(auto_unlock_path(&state, Some("r1")).unwrap(), low);
        // R2 / context-free reads own no record → pure detection (higher).
        assert_eq!(auto_unlock_path(&state, None).unwrap(), high);

        // The recorded file vanished → hard error.
        std::fs::remove_file(&low).unwrap();
        assert!(auto_unlock_path(&state, Some("r1")).unwrap_err().contains("key_file_unavailable"));

        // Re-recording over a LIVE id refuses (no resurrection).
        assert!(record_pending_request(
            &state,
            "r1",
            high.clone(),
            String::new(),
            0,
            RecordedCall::LegacyImplicit
        )
        .is_err());

        // Cancel R1 → tombstone: a late submission is REFUSED.
        state.cancel_unlock(crate::omtn_profiles::DEFAULT_PROFILE_ID, "r1");
        let err = auto_unlock_path(&state, Some("r1")).unwrap_err();
        assert!(err.contains("cancelled"), "unexpected: {err}");

        // Terminal records can be reclaimed by new requests.
        record_pending_request(
            &state,
            "r2",
            high.clone(),
            String::new(),
            0,
            RecordedCall::LegacyImplicit,
        )
        .unwrap();
        assert_eq!(auto_unlock_path(&state, Some("r2")).unwrap(), high);
    });
}

#[test]
fn pending_requests_cap_reclaims_terminal_records() {
    let state = IdentityState::default();
    for i in 0..PENDING_REQUESTS_CAP {
        record_pending_request(
            &state,
            &format!("r{i}"),
            PathBuf::from(format!("/k{i}")),
            String::new(),
            0,
            RecordedCall::LegacyImplicit,
        )
        .unwrap();
    }
    let register = |id: &str| {
        record_pending_request(
            &state,
            id,
            PathBuf::from(format!("/{id}")),
            String::new(),
            0,
            RecordedCall::LegacyImplicit,
        )
    };
    // Cancel a non-oldest request to distinguish reclamation from FIFO eviction.
    state.cancel_unlock(crate::omtn_profiles::DEFAULT_PROFILE_ID, "r5");
    register("new").unwrap();
    assert!(register("new").is_err());
    assert!(register("r0").is_err());
    register("r5").expect("terminal record should have been reclaimed");
}

/// Bind (scope, device) to a registered key. First bind, replace and re-bind
/// all go through the same forced confirmation (contract §4: new kind
/// `identity-device-binding-change`, explicitly FIRST_SET-gated).
/// Best-effort multi-window refresh signal after a SUCCESSFUL identity
/// config mutation (gitea#5 step 3, contract §1.2 invalidation chain).
/// Carries NO registry, pubkey or path data — windows re-query
/// identity_key_registry and re-validate their snapshots against native.
/// Timeliness only: the native version checks stay the security boundary;
/// a page that misses this event still fails closed on stale versions.
fn notify_identity_registry_changed(app: &tauri::AppHandle, profile_id: &str) {
    // Notify every window OF THIS PROFILE (standalone terminal windows have
    // their own labels), never another profile — a name/key change in one
    // server's identity space must not churn another's registry view.
    let state = app.state::<crate::ProfilesState>();
    for label in app.webview_windows().keys() {
        if state
            .binding(label)
            .is_some_and(|b| b.profile_id == profile_id)
        {
            let _ = app.emit_to(label.as_str(), "identity-registry-changed", ());
        }
    }
}

/// The registry view for an explicit profile (the command wrapper uses it
/// after a binding mutation, where the caller's window is still at hand).
fn registry_view_for(
    state: &IdentityState,
    profile_id: &str,
) -> Result<RegistryView, String> {
    let store = current_store_for(profile_id)?;
    Ok(build_registry_view_for(&store, state, profile_id))
}

#[tauri::command]
pub async fn identity_device_binding_set(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    scope: String,
    device_id: String,
    key_id: String,
) -> Result<RegistryView, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let store = current_store_for(&profile_id)?;
    let target = store
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .cloned()
        .ok_or("identity_key_not_found")?;
    let old_binding = store
        .bindings
        .get(&scope)
        .and_then(|devices| devices.get(&device_id))
        .map(|entry| OldBinding {
            key_id: entry["key_id"].as_str().unwrap_or_default().to_string(),
            version: entry["binding_version"].as_u64().unwrap_or(0),
        });
    let old_entry = old_binding
        .as_ref()
        .and_then(|b| store.keys.iter().find(|k| k.key_id == b.key_id));
    let (eff_key, eff_version) = identity_registry::effective_binding(&store, &scope, &device_id);
    // The CURRENT key the device uses — for a first bind that is the key it
    // FOLLOWS, not "nothing" (the user must see what they are switching
    // away from; codex review round 2, finding 5).
    let current_entry = old_entry.or_else(|| {
        eff_key
            .as_ref()
            .and_then(|id| store.keys.iter().find(|k| &k.key_id == id))
    });
    let eff_pubkey = eff_key
        .as_ref()
        .and_then(|id| store.keys.iter().find(|k| &k.key_id == id))
        .map(|k| k.pubkey_ssh.clone());

    let fields = binding_change_fields(
        &scope,
        &device_id,
        Some(&target),
        current_entry,
        None,
        old_binding.is_some(),
    );
    let payload = serde_json::json!({
        "profileId": profile_id,
        "op": "set",
        "scope": scope,
        "deviceId": device_id,
        "target": { "keyId": key_id, "pubkey": target.pubkey_ssh },
        "oldBinding": old_binding,
        "oldEffective": { "keyId": eff_key, "version": eff_version, "pubkey": eff_pubkey },
    });
    run_binding_confirm(&app, fields, payload).await?;
    notify_identity_registry_changed(&app, &profile_id);
    registry_view_for(&app.state::<IdentityState>(), &profile_id)
}

/// Remove the (scope, device) binding — the device returns to following the
/// default key. Same forced confirmation class (contract §4: 解除); the
/// confirm shows the key it will fall back to.
#[tauri::command]
pub async fn identity_device_binding_clear(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    scope: String,
    device_id: String,
) -> Result<RegistryView, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let store = current_store_for(&profile_id)?;
    let old_binding = store
        .bindings
        .get(&scope)
        .and_then(|devices| devices.get(&device_id))
        .map(|entry| OldBinding {
            key_id: entry["key_id"].as_str().unwrap_or_default().to_string(),
            version: entry["binding_version"].as_u64().unwrap_or(0),
        });
    let Some(old_binding) = old_binding else {
        // Nothing bound: nothing to approve, nothing to invalidate.
        return registry_view_for(&app.state::<IdentityState>(), &profile_id);
    };
    let old_entry = store.keys.iter().find(|k| k.key_id == old_binding.key_id);
    let follow_entry = identity_registry::follower_key_id(&store)
        .and_then(|id| store.keys.iter().find(|k| k.key_id == id));
    let (eff_key, eff_version) = identity_registry::effective_binding(&store, &scope, &device_id);

    let eff_pubkey = eff_key
        .as_ref()
        .and_then(|id| store.keys.iter().find(|k| &k.key_id == id))
        .map(|k| k.pubkey_ssh.clone());
    let fields = binding_change_fields(&scope, &device_id, None, old_entry, follow_entry, true);
    let payload = serde_json::json!({
        "profileId": profile_id,
        "op": "clear",
        "scope": scope,
        "deviceId": device_id,
        "oldBinding": old_binding,
        "oldEffective": { "keyId": eff_key, "version": eff_version, "pubkey": eff_pubkey },
    });
    run_binding_confirm(&app, fields, payload).await?;
    notify_identity_registry_changed(&app, &profile_id);
    registry_view_for(&app.state::<IdentityState>(), &profile_id)
}

/// Switch the global default key (contract §4: 全局默认切换 is gated too).
/// `key_id: None` re-roots to the single-key implicit state — only legal
/// while at most one key is registered.
#[tauri::command]
pub async fn identity_default_key_set(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    key_id: Option<String>,
) -> Result<RegistryView, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let store = current_store_for(&profile_id)?;
    let target = match &key_id {
        Some(id) => store
            .keys
            .iter()
            .find(|k| &k.key_id == id)
            .cloned()
            .ok_or("identity_key_not_found")?,
        None => {
            if store.keys.len() > 1 {
                return Err(
                    "identity registry invariant violated: multiple keys with no default"
                        .to_string(),
                );
            }
            store
                .keys
                .first()
                .cloned()
                .ok_or("identity_key_not_found")?
        }
    };
    let old_entry = store
        .default_key_id
        .as_ref()
        .and_then(|id| store.keys.iter().find(|k| &k.key_id == id));
    let mut fields = Vec::new();
    if let Some(old) = old_entry {
        fields.push(crate::omtn_confirm::ConfirmField {
            label: "nc_binding_current_key".to_string(),
            value: old.pubkey_ssh.clone(),
            value_is_key: false,
        });
    }
    fields.push(crate::omtn_confirm::ConfirmField {
        label: "nc_binding_target_key".to_string(),
        value: target.pubkey_ssh.clone(),
        value_is_key: false,
    });
    fields.push(crate::omtn_confirm::ConfirmField {
        label: "nc_binding_change".to_string(),
        value: "nc_binding_change_default".to_string(),
        value_is_key: true,
    });
    let payload = serde_json::json!({
        "profileId": profile_id,
        "op": "default",
        "target": { "keyId": key_id, "pubkey": target.pubkey_ssh },
        "oldDefault": store.default_key_id,
        "oldDefaultVersion": store.default_version,
        // Re-root approval: the display target is the LONE entry the user
        // saw — the apply must verify the store still resolves to exactly
        // that identity, or the null approval would act on a different key
        // (codex round 4, finding 2).
        "expectedLone": { "keyId": target.key_id, "pubkey": target.pubkey_ssh },
    });
    run_binding_confirm(&app, fields, payload).await?;
    notify_identity_registry_changed(&app, &profile_id);
    registry_view_for(&app.state::<IdentityState>(), &profile_id)
}

/// The apply step the confirm resolver runs on approval. Re-reads the store
/// under the config write lock and re-validates BOTH the explicit binding
/// state AND the effective identity the approval showed: a binding or default
/// that moved between prepare and approval fails the apply and the parked
/// command reports the STRUCTURED error — the approval is single-use and
/// never applies against a different world (contract §4).
pub fn apply_confirmed_binding_change(payload: &serde_json::Value) -> Result<(), String> {
    let _guard = crate::omta_config_write_lock();
    // The approval belongs to the profile that PREPARED it (issue #18). The
    // confirm window has no profile binding, so the payload carries it.
    let profile_id = payload["profileId"]
        .as_str()
        .ok_or_else(|| "missing profileId in pending change".to_string())?;
    let mut cfg = identity_registry::read_config_strict_for(profile_id)?
        .unwrap_or_else(|| serde_json::json!({}));
    // A pending legacy pair must be folded in before the approval is judged
    // against the store — otherwise approval could reject (or worse, apply
    // against) a pre-migration world the registry never saw.
    if let identity_registry::MigrationOutcome::Migrated { .. } =
        migrate_legacy_custom_key(&mut cfg)?
    {
        crate::write_config_for_profile(profile_id, &cfg)?;
    }
    let mut store = identity_registry::read_store(&cfg)?;
    identity_registry::validate_invariants(&store)?;

    let stale = || "identity_binding_changed since confirmation; retry".to_string();
    let op = payload["op"].as_str().unwrap_or_default().to_string();

    // ── guard (all ops): the approval pinned the TARGET's full public key —
    // the entry it names must still hold exactly that key. A null-default
    // op has no target and skips naturally.
    {
        let target_key_id = payload["target"]["keyId"].as_str();
        let target_pubkey = payload["target"]["pubkey"].as_str();
        if let (Some(id), Some(pubkey)) = (target_key_id, target_pubkey) {
            match store.keys.iter().find(|k| k.key_id == id) {
                Some(entry) => {
                    let registered =
                        ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh).map_err(|e| {
                            format!(
                                "identity config corrupt: registered public key unparsable: {e}"
                            )
                        })?;
                    let approved = ssh_key::PublicKey::from_openssh(pubkey).map_err(|e| {
                        format!("identity config corrupt: approved public key unparsable: {e}")
                    })?;
                    if !identity_registry::same_public_key(&registered, &approved) {
                        return Err(stale());
                    }
                }
                None => return Err("identity_key_not_found".to_string()),
            }
        }
    }

    // ── guard (null-default only): the approval showed the LONE entry the
    // re-root would fall back to; the store must still hold exactly that
    // identity (full public key), else the null approval would re-root a
    // different key.
    if op == "default" && payload["target"]["keyId"].is_null() {
        let expected = &payload["expectedLone"];
        let expected_id = expected["keyId"].as_str();
        let expected_pubkey = expected["pubkey"].as_str();
        let lone = store.keys.first();
        let matches = match (expected_id, expected_pubkey, lone) {
            (Some(id), Some(pubkey), Some(entry)) => {
                entry.key_id == id
                    && ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh)
                        .map(|reg| {
                            ssh_key::PublicKey::from_openssh(pubkey)
                                .map(|app| identity_registry::same_public_key(&reg, &app))
                                .unwrap_or(false)
                        })
                        .unwrap_or(false)
            }
            (None, None, None) => true,
            _ => false,
        };
        if !matches {
            return Err(stale());
        }
    }

    // ── guard: the world must still look like what the approval showed ──
    match op.as_str() {
        "set" | "clear" => {
            let scope = payload["scope"]
                .as_str()
                .ok_or("confirmed payload lacks scope")?;
            let device = payload["deviceId"]
                .as_str()
                .ok_or("confirmed payload lacks deviceId")?;
            let old_binding: Option<OldBinding> =
                serde_json::from_value(payload["oldBinding"].clone()).map_err(|e| e.to_string())?;
            let old_effective = &payload["oldEffective"];

            let live_binding = store
                .bindings
                .get(scope)
                .and_then(|devices| devices.get(device))
                .map(|entry| {
                    (
                        entry["key_id"].as_str().unwrap_or_default().to_string(),
                        entry["binding_version"].as_u64().unwrap_or(0),
                    )
                });
            let live_binding_matches = match (&old_binding, &live_binding) {
                (Some(old), Some((key, version))) => old.key_id == *key && old.version == *version,
                (None, None) => true,
                _ => false,
            };
            let (live_key, live_version) =
                identity_registry::effective_binding(&store, scope, device);
            let effective_matches = old_effective["keyId"].as_str() == live_key.as_deref()
                && old_effective["version"].as_u64() == Some(live_version);
            if !live_binding_matches || !effective_matches {
                return Err(stale());
            }
        }
        "default" => {
            let old_default: Option<String> =
                serde_json::from_value(payload["oldDefault"].clone()).map_err(|e| e.to_string())?;
            let old_version = payload["oldDefaultVersion"].as_u64().unwrap_or(0);
            if store.default_key_id != old_default || store.default_version != old_version {
                return Err(stale());
            }
        }
        other => return Err(format!("unknown binding op: {other}")),
    }

    // ── apply ──
    match op.as_str() {
        "set" => {
            let scope = payload["scope"]
                .as_str()
                .ok_or("confirmed payload lacks scope")?;
            let device = payload["deviceId"]
                .as_str()
                .ok_or("confirmed payload lacks deviceId")?;
            // Consume the SAME nested shape the prepare side wrote.
            let key_id = payload["target"]["keyId"]
                .as_str()
                .ok_or("confirmed payload lacks keyId")?;
            identity_registry::set_binding(&mut store, scope, device, key_id)?;
        }
        "clear" => {
            let scope = payload["scope"]
                .as_str()
                .ok_or("confirmed payload lacks scope")?;
            let device = payload["deviceId"]
                .as_str()
                .ok_or("confirmed payload lacks deviceId")?;
            identity_registry::clear_binding(&mut store, scope, device)?;
        }
        "default" => {
            match payload["target"]["keyId"].as_str() {
                Some(key_id) => identity_registry::set_default_key(&mut store, key_id)?,
                None => {
                    // Re-root to the single-key implicit state (≤1 entry —
                    // the prepare side validated this).
                    if store.keys.len() > 1 {
                        return Err(
                            "identity registry invariant violated: multiple keys with no default"
                                .to_string(),
                        );
                    }
                    store.default_key_id = None;
                    identity_registry::bump_default_version(&mut store);
                }
            }
            // The legacy pair mirrors the effective default for native
            // downgrades and the legacy settings page (single source of
            // truth: the registry).
            mirror_legacy_to_default(&mut cfg, &store);
        }
        _ => unreachable!("validated above"),
    }
    identity_registry::write_store_to_config(&mut cfg, &store);
    crate::write_config_for_profile(profile_id, &cfg)
}

/// Keep the legacy `identity_custom_key_*` pair a MIRROR of the registry's
/// effective default key, so a downgraded omtn binary and the legacy
/// settings page always describe the identity the registry actually uses.
/// The registry is the single source of truth; the pair is a projection.
pub(crate) fn mirror_legacy_to_default(cfg: &mut serde_json::Value, store: &RegistryStore) {
    let Some(obj) = cfg.as_object_mut() else {
        return;
    };
    let effective = identity_registry::follower_key_id(store)
        .and_then(|id| store.keys.iter().find(|k| k.key_id == id).cloned());
    match effective.clone().and_then(|entry| entry.path) {
        Some(path) => {
            let pubkey = effective.map(|entry| entry.pubkey_ssh).unwrap_or_default();
            obj.insert(
                "identity_custom_key_path".to_string(),
                serde_json::Value::String(path),
            );
            obj.insert(
                "identity_custom_key_pubkey".to_string(),
                serde_json::Value::String(pubkey),
            );
        }
        // Default is the auto key or the implicit state: the legacy pair
        // must be EMPTY (auto-detection), never a stale explicit file.
        None => {
            obj.remove("identity_custom_key_path");
            obj.remove("identity_custom_key_pubkey");
        }
    }
}

// ─── #227 B1: custom global identity key (native-registered, confirm-gated) ───
//
// The renderer NEVER passes a key path to signing commands (issue #128). A
// custom key file is chosen via the native dialog, PROBED here (parse +
// Ed25519 check + public key), and only after the sensitive-confirm gate
// approves does native persist {path, confirmed public key} in its own
// config. Resolution then prefers that file; a file that goes missing or
// whose public key diverges from the confirmed one STOPS signing instead
// of silently falling back (design constraint 2 of issue #227).
//
// B2-a: the apply step writes a REGISTRY entry (authoritative) and keeps the
// legacy two-key pair in sync, so a downgraded omtn binary resolves the same
// key (contract §3).

/// What the confirm gate must re-approve: the file and the exact public
/// key it held at confirmation time.
#[derive(serde::Serialize, Clone)]
pub struct CustomKeyStatus {
    /// Absolute path of the registered custom key file; absent when the
    /// app follows the auto-detection order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The public key the file held when it was confirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed_pubkey_ssh: Option<String>,
    /// live = the file currently parses and matches the confirmed key.
    pub live: bool,
    /// Detail when the file is missing, unparsable, or key-changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Parse a candidate key file WITHOUT decrypting it: the public key of an
/// encrypted OpenSSH key is in the clear, so the confirm gate can show the
/// identity before any passphrase exists. Ed25519-only, matching the
/// signing key extraction.
///
/// The read is capped and regular-files-only (issue #16 W5-03): a device node
/// or FIFO never blocks, an oversized file is refused before it is read.
fn probe_custom_key_file(path: &std::path::Path) -> Result<(String, bool), String> {
    let pem = read_key_file_capped(path)?;
    let key = PrivateKey::from_openssh(pem.as_str())
        .map_err(|e| format!("key_file_invalid: failed to parse key: {e}"))?;
    if !identity_registry::is_terminal_identity_algorithm(&key.algorithm()) {
        return Err("key_file_invalid: unsupported terminal identity algorithm".to_string());
    }
    let pubkey = key
        .public_key()
        .to_openssh()
        .map_err(|e| format!("key_file_invalid: failed to encode public key: {e}"))?;
    Ok((pubkey, key.is_encrypted()))
}

/// Live status of the native-registered custom key file, if any.
#[tauri::command]
pub fn identity_custom_key_status(window: tauri::WebviewWindow) -> CustomKeyStatus {
    // Never fall back to the default profile: an unbound business window is
    // a bug or a half-deleted profile, and default's key path is not its.
    // `require_window_profile` also rejects a bound label whose profile is no
    // longer ACTIVE (Deleting), so a tombstoned profile cannot keep serving
    // its key path/public key to a still-open window.
    let Ok(profile) = crate::require_window_profile(&window) else {
        return CustomKeyStatus {
            path: None,
            confirmed_pubkey_ssh: None,
            live: false,
            problem: Some("window_not_bound".to_string()),
        };
    };
    let profile_id = profile.id;
    custom_key_status_for(crate::custom_identity_key_entry_for(&profile_id))
}

/// The status computation on an already-read entry, so it is testable
/// without touching the process environment (the command wraps it).
fn custom_key_status_for(entry: Option<(String, String)>) -> CustomKeyStatus {
    match entry {
        Some((path, confirmed)) => {
            // The path exactly as it was confirmed (no trimming — codex
            // round 3): the file probed here is the file the user approved.
            let problem = match probe_custom_key_file(std::path::Path::new(&path)) {
                Ok((pubkey, _)) if pubkey != confirmed => Some("identity_key_changed".to_string()),
                Ok(_) => None,
                Err(e) => Some(e),
            };
            CustomKeyStatus {
                path: Some(path),
                confirmed_pubkey_ssh: Some(confirmed),
                live: problem.is_none(),
                problem,
            }
        }
        None => CustomKeyStatus {
            path: None,
            confirmed_pubkey_ssh: None,
            live: false,
            problem: None,
        },
    }
}

/// Native file picker for a candidate custom key file. Returns the chosen
/// path WITHOUT registering anything — registration is confirm-gated and
/// happens in [`identity_custom_key_set`].
///
/// issue #16 W5-03: the picked path is also remembered natively, because it
/// is the ONLY path the following `set` may open. Without that the page could
/// hand `set` any path and learn (before any confirmation) whether it exists
/// and parses as an Ed25519 key, or point it at an endless file.
#[tauri::command]
pub async fn identity_custom_key_pick(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, IdentityState>,
) -> Result<Option<String>, String> {
    crate::require_window_profile(&window)?;
    let instance_id = window
        .app_handle()
        .state::<crate::ProfilesState>()
        .binding(window.label())
        .ok_or("window is not bound")?
        .instance_id;
    // blocking_pick_file must stay off the main thread; async commands run
    // on the tokio worker pool (same pattern as the installer save dialog).
    let picked = tokio::task::spawn_blocking(move || -> Result<Option<PathBuf>, String> {
        let picked = tauri_plugin_dialog::DialogExt::dialog(&app)
            .file()
            .blocking_pick_file();
        let Some(picked) = picked else {
            return Ok(None);
        };
        let path = picked
            .as_path()
            .ok_or("unsupported file source")?
            .to_path_buf();
        Ok(Some(path))
    })
    .await
    .map_err(|e| format!("dialog task failed: {e}"))
    // JoinError, then the picker's own error.
    ??;
    let Some(path) = picked else {
        return Ok(None);
    };
    // The page echoes this string back in `set` and the registry stores it
    // as JSON — both are UTF-8 only. A path that is not valid Unicode is
    // refused here, by name, instead of being echoed lossily and then
    // naming a different file (codex round 2).
    let shown = path
        .to_str()
        .ok_or_else(|| {
            format!(
                "key_file_unsupported_path: cannot register a key file whose name is not valid Unicode: {}",
                path.to_string_lossy()
            )
        })?
        .to_string();
    state.note_picked_key_path(instance_id, path);
    Ok(Some(shown))
}

/// The path a `set` may open: exactly the path the user picked in the
/// native picker, handed back as it was handed out (single use, expiring
/// with the pick window). Nothing else is ever opened (issue #16 W5-03).
fn claim_picked_key_path(state: &IdentityState, instance_id: u64, page_path: &str) -> Result<PathBuf, String> {
    if page_path.is_empty() {
        return Err("key path is empty".to_string());
    }
    // One value for everything that follows — consumed, probed, shown and
    // persisted as the SAME path: the picker's own value, matched against
    // the page's string byte-for-byte. No trimming (a trailing space is a
    // legal POSIX file-name character, codex round 2) and no re-building
    // from the page's string (codex round 3).
    state
        .take_picked_key_path(instance_id, page_path)
        .ok_or_else(|| "key_file_unpicked: choose the key file in the file picker first".to_string())
}

/// Register a custom identity key file. Probes the file (readable, OpenSSH
/// Ed25519), then gates on the sensitive confirm — the approval binds the
/// FILE to the PUBLIC KEY shown, and the apply step persists both.
///
/// The probe has to run BEFORE the confirm (the confirm shows the key), so
/// the path must be one the user just picked in the native picker (issue #16
/// W5-03): the pick is consumed here, and any other path is refused unread.
#[tauri::command]
pub async fn identity_custom_key_set(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, IdentityState>,
    path: String,
) -> Result<CustomKeyStatus, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let instance_id = window
        .app_handle()
        .state::<crate::ProfilesState>()
        .binding(window.label())
        .ok_or("window is not bound")?
        .instance_id;
    let path = claim_picked_key_path(&state, instance_id, &path)?;
    let (pubkey, _encrypted) = probe_custom_key_file(&path)?;
    let replacing = crate::custom_identity_key_entry_for(&profile_id).is_some();
    // Shown and stored as the exact string the page echoed back (the pick
    // guaranteed it is the picker's own path, valid Unicode).
    let path = path.to_string_lossy().to_string();

    let mut fields = vec![crate::omtn_confirm::ConfirmField {
        label: "nc_identity_keypath_file".to_string(),
        value: path.clone(),
        value_is_key: false,
    }];
    fields.push(crate::omtn_confirm::ConfirmField {
        label: "nc_identity_keypath_pubkey".to_string(),
        value: pubkey.clone(),
        value_is_key: false,
    });
    fields.push(crate::omtn_confirm::ConfirmField {
        label: "nc_identity_keypath_change".to_string(),
        value: if replacing {
            "nc_identity_keypath_change_replace".to_string()
        } else {
            "nc_identity_keypath_change_new".to_string()
        },
        value_is_key: true,
    });

    let payload = serde_json::json!({ "profileId": profile_id, "path": path, "pubkey": pubkey });
    let token = crate::confirm_store().prepare_forced(
        crate::omtn_confirm::ConfirmRequest {
            kind: "identity-key-path-change".to_string(),
            title: "nc_identity_keypath_title".to_string(),
            message: "nc_identity_keypath_message".to_string(),
            fields,
        },
        payload,
    )?;
    let rx = crate::confirm_store().attach_waiter(&token)?;
    crate::set_active_confirm_token(Some(token.clone()));
    crate::open_sensitive_confirm_window(&app, &token)?;
    crate::wait_for_confirm_decision(&app, rx, "custom key registration declined").await?;
    notify_identity_registry_changed(&app, &profile_id);
    Ok(identity_custom_key_status(window))
}

/// Clear the custom key registration and return to auto-detection. Also
/// confirm-gated: it re-roots the signing identity just as hard as setting
/// one, and remote authorizations for the custom key keep existing.
#[tauri::command]
pub async fn identity_custom_key_clear(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let Some((path, pubkey)) = crate::custom_identity_key_entry_for(&profile_id) else {
        return Ok(());
    };
    // Pin WHICH registry entry this clear removes AND the whole old state
    // the approval showed: the legacy pair (path + pubkey), the effective
    // default identity and the default version. The apply re-checks every
    // item, so a pair swapped or an identity A→B→A re-confirmed while the
    // prompt was open cannot be cleared by a stale approval (codex B2-a
    // review round 5, finding 3). SAME view the apply will use: migrate a
    // good pair first (so the pin is the migrated entry), tolerate a broken
    // file (pin = None, and the apply removes the bare pair).
    let (pinned_key_id, pinned_pair, pinned_default_version, pinned_follower) = {
        let _guard = crate::omta_config_write_lock();
        match snapshot_with_migration_assuming_lock_for(&profile_id, true) {
            Ok((cfg, store)) => {
                let pair = match (
                    cfg.get("identity_custom_key_path").and_then(|v| v.as_str()),
                    cfg.get("identity_custom_key_pubkey")
                        .and_then(|v| v.as_str()),
                ) {
                    (Some(p), Some(k)) if !p.trim().is_empty() && !k.trim().is_empty() => {
                        Some((p.to_string(), k.to_string()))
                    }
                    _ => None,
                };
                let pin = pair
                    .as_ref()
                    .and_then(|(p, _)| {
                        store
                            .keys
                            .iter()
                            .find(|k| k.path.as_deref() == Some(p.as_str()))
                    })
                    .map(|k| k.key_id.clone());
                (
                    pin,
                    pair,
                    store.default_version,
                    identity_registry::follower_key_id(&store),
                )
            }
            Err(_) => (None, None, 0, None),
        }
    };
    // Display exactly the pair the pins captured (same read under the same
    // lock) — never a fresher pair than the approval pins.
    let (shown_path, shown_pubkey) = pinned_pair.clone().unwrap_or((path, pubkey));
    let fields = vec![
        crate::omtn_confirm::ConfirmField {
            label: "nc_identity_keypath_file".to_string(),
            value: shown_path,
            value_is_key: false,
        },
        crate::omtn_confirm::ConfirmField {
            label: "nc_identity_keypath_pubkey".to_string(),
            value: shown_pubkey,
            value_is_key: false,
        },
        crate::omtn_confirm::ConfirmField {
            label: "nc_identity_keypath_change".to_string(),
            value: "nc_identity_keypath_change_clear".to_string(),
            value_is_key: true,
        },
    ];
    let payload = serde_json::json!({
        "profileId": profile_id,
        "clear": true,
        "keyId": pinned_key_id,
        "pinnedPair": match &pinned_pair {
            Some((p, k)) => serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": p, "pubkey": k }),
            None => serde_json::Value::Null,
        },
        "pinnedDefaultVersion": pinned_default_version,
        "pinnedFollower": pinned_follower,
    });
    let token = crate::confirm_store().prepare_forced(
        crate::omtn_confirm::ConfirmRequest {
            kind: "identity-key-path-change".to_string(),
            title: "nc_identity_keypath_title".to_string(),
            message: "nc_identity_keypath_message".to_string(),
            fields,
        },
        payload,
    )?;
    let rx = crate::confirm_store().attach_waiter(&token)?;
    crate::set_active_confirm_token(Some(token.clone()));
    crate::open_sensitive_confirm_window(&app, &token)?;
    crate::wait_for_confirm_decision(&app, rx, "custom key removal declined").await?;
    notify_identity_registry_changed(&app, &profile_id);
    Ok(())
}

/// The apply step the confirm resolver runs on approval (single-use token,
/// payload exactly what the user saw). Writes the registry entry — and the
/// legacy pair, for native-downgrade coherence — or clears them, and drops
/// the cached identity so the next AUTH re-resolves.
pub fn apply_confirmed_identity_key_path(
    state: &IdentityState,
    payload: &serde_json::Value,
) -> Result<(), String> {
    // Same shared config-write transaction as `omta_update_set_config`: the
    // whole read-modify-write holds the lock, so a concurrent settings save
    // cannot resurrect its pre-confirmation snapshot and silently undo the
    // approved registration (codex review 2026-09-13).
    let _guard = crate::omta_config_write_lock();
    let profile_id = payload["profileId"]
        .as_str()
        .ok_or_else(|| "missing profileId in pending change".to_string())?;
    let mut cfg = identity_registry::read_config_strict_for(profile_id)?
        .unwrap_or_else(|| serde_json::json!({}));
    // Fold a pending legacy pair in first — the apply IS a recovery flow, so
    // a file-level legacy failure does not block it (the payload pins the
    // new state); a GOOD pair is migrated so the payload is judged against
    // the same view the prepare side pinned.
    match migrate_legacy_custom_key(&mut cfg)? {
        identity_registry::MigrationOutcome::Migrated { .. } => {
            crate::write_config_for_profile(profile_id, &cfg)?;
            // Re-read so the payload is judged against the MIGRATED file.
            cfg = identity_registry::read_config_strict_for(profile_id)?
                .unwrap_or_else(|| serde_json::json!({}));
        }
        identity_registry::MigrationOutcome::LegacyUnavailable { reason } => {
            tracing::warn!(
                "identity: custom-key apply proceeds over an unmigrated legacy pair ({reason})"
            );
        }
        _ => {}
    }
    write_identity_key_entry_to_config(&mut cfg, payload)?;
    crate::write_config_for_profile(profile_id, &cfg)?;
    state.drop_cached_identity_for( profile_id);
    Ok(())
}

/// The pure half of [`apply_confirmed_identity_key_path`]: what the user
/// approved lands in the config store, byte-for-byte what the confirm
/// surface showed.
///
/// The registry is the source of truth; the legacy pair is kept as a MIRROR
/// of the effective default key (native downgrade + legacy settings page).
/// A re-confirmation of a file whose KEY changed is a replace: the candidate
/// store is validated completely (no dangling default/bindings for the old
/// keyId) BEFORE anything is committed; the confirm surface pinned the key
/// it clears so the apply can never delete a different entry than the user
/// approved (codex B2-a review).
fn write_identity_key_entry_to_config(
    cfg: &mut serde_json::Value,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let stale_msg = || {
        "identity_binding_changed: the registered key changed during confirmation; retry"
            .to_string()
    };
    let mut store = identity_registry::read_store(cfg)?;
    identity_registry::validate_invariants(&store)?;
    // What the world looked like before this approval — any change to the
    // EFFECTIVE default identity (explicit default OR the implicit lone
    // entry) that no bump has already recorded must be made observable, or
    // an old (keyId, version) snapshot re-validates against the new
    // identity (codex round 3 finding 2, round 4 finding 2: the implicit
    // single-key state never touches default_key_id).
    let pre_effective_default = identity_registry::follower_key_id(&store);
    let pre_default_version = store.default_version;
    let obj = cfg.as_object_mut().ok_or("config store is not an object")?;
    if payload.get("clear").is_some() {
        // The approval pinned WHICH entry it clears; the live legacy path
        // must still point at that entry, else the world moved.
        let legacy_path = obj
            .get("identity_custom_key_path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let pinned: Option<String> = serde_json::from_value(
            payload
                .get("keyId")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|e| e.to_string())?;
        let live_entry = legacy_path.as_ref().and_then(|path| {
            store
                .keys
                .iter()
                .find(|k| k.path.as_deref() == Some(path.as_str()))
                .map(|k| k.key_id.clone())
        });
        // The approval pinned the WHOLE old state: pair (path+pubkey),
        // effective default identity and default version. Any movement —
        // a swapped pair, a re-confirmation of the same keyId after an
        // A→B→A, a default switch — fails the stale approval (round 5,
        // finding 3).
        let live_pair = match (
            obj.get("identity_custom_key_path").and_then(|v| v.as_str()),
            obj.get("identity_custom_key_pubkey")
                .and_then(|v| v.as_str()),
        ) {
            (Some(p), Some(k)) if !p.trim().is_empty() && !k.trim().is_empty() => {
                Some((p.to_string(), k.to_string()))
            }
            _ => None,
        };
        let pinned_pair: Option<PinnedPair> = serde_json::from_value(
            payload
                .get("pinnedPair")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|e| e.to_string())?;
        let pinned_pair = pinned_pair.map(|p| (p.path, p.pubkey));
        let pinned_version = payload
            .get("pinnedDefaultVersion")
            .and_then(|v| v.as_u64())
            .ok_or("confirmed clear payload lacks pinnedDefaultVersion")?;
        let pinned_follower: Option<String> = serde_json::from_value(
            payload
                .get("pinnedFollower")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|e| e.to_string())?;
        if live_pair != pinned_pair
            || store.default_version != pinned_version
            || identity_registry::follower_key_id(&store) != pinned_follower
        {
            return Err(stale_msg());
        }
        match (&pinned, &live_entry) {
            // No registry entry at the legacy path (pre-migration clear):
            // removing the pair alone is the whole operation.
            (None, None) => {}
            (Some(pinned), Some(live)) if pinned == live => {
                identity_registry::remove_entry(&mut store, live)?;
            }
            _ => {
                return Err(stale_msg());
            }
        }
        obj.remove("identity_custom_key_path");
        obj.remove("identity_custom_key_pubkey");
        bump_if_default_moved(&mut store, pre_effective_default, pre_default_version);
        identity_registry::validate_invariants(&store)?;
        identity_registry::write_store_to_config(cfg, &store);
        return Ok(());
    }
    let path = payload
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("confirmed payload lacks the key path")?;
    let pubkey = payload
        .get("pubkey")
        .and_then(|v| v.as_str())
        .ok_or("confirmed payload lacks the public key")?;
    // Derive from the live file — it was probed moments ago and the confirm
    // gate binds the approval to exactly this public key. Same bounded read
    // as the probe (codex round 2): this runs under the config write lock, so
    // a FIFO or a file that grew since the probe must not stall or flood it.
    let live_key = match read_key_file_capped(std::path::Path::new(path)) {
        Ok(pem) => ssh_key::PrivateKey::from_openssh(pem.as_str()).ok(),
        Err(e) if e.starts_with("key_file_unavailable") => None,
        Err(e) => return Err(format!("confirmed key file is unusable before apply: {e}")),
    };
    let Some(live_key) = live_key else {
        return Err("confirmed key file vanished before apply".to_string());
    };
    let key_id = identity_registry::key_id_from_pubkey(live_key.public_key())?;
    // The confirm surface pinned a rendered public key; the file must still
    // hold EXACTLY that key at apply time (a swap between prepare and
    // approval is identity_binding_changed, not a silent registration of
    // whatever lives there now — codex review round 2, finding 6).
    let approved_key = ssh_key::PublicKey::from_openssh(pubkey)
        .map_err(|e| format!("identity config corrupt: approved public key unparsable: {e}"))?;
    if !identity_registry::same_public_key(live_key.public_key(), &approved_key) {
        return Err(
            "identity_binding_changed: the key file changed during confirmation; retry".to_string(),
        );
    }

    let existing = store
        .keys
        .iter()
        .find(|k| k.path.as_deref() == Some(path))
        .cloned();
    match existing {
        // Idempotent re-confirm ONLY when path AND full public key agree —
        // an entry that merely shares the keyId is inconsistent state that
        // must fail loudly, not succeed silently (codex round 3, F10).
        Some(ref entry) if entry.key_id == key_id => {
            let registered = ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh).map_err(|e| {
                format!("identity config corrupt: registered public key unparsable: {e}")
            })?;
            if !identity_registry::same_public_key(&registered, &approved_key) {
                return Err("identity_key_collision".to_string());
            }
        }
        // The file now holds a DIFFERENT key → replace, with full reference
        // maintenance: the default follows the path's new content, and any
        // device binding to the OLD key must be cleared FIRST (the user
        // clears them in the UI) — a dangling binding can never be written.
        Some(ref old) => {
            let bound: Vec<(String, String)> = store
                .bindings
                .iter()
                .flat_map(|(scope, devices)| {
                    devices
                        .as_object()
                        .into_iter()
                        .flat_map(|map| map.keys())
                        .filter_map(move |device| {
                            let bound_key =
                                devices.as_object().unwrap()[device]["key_id"].as_str()?;
                            (bound_key == old.key_id).then(|| (scope.clone(), device.clone()))
                        })
                })
                .collect();
            if !bound.is_empty() {
                return Err(format!(
                    "identity_key_in_use: {} device binding(s) still reference the key this file used to hold — clear them first",
                    bound.len()
                ));
            }
            // Replacement goes through register_entry too: the new keyId may
            // already exist under a different path, and uniqueness must be
            // enforced by the same code path as first registration.
            store.keys.retain(|k| k.key_id != old.key_id);
            if store.default_key_id.as_deref() == Some(old.key_id.as_str()) {
                store.default_key_id = Some(key_id.clone());
            }
            identity_registry::register_entry(
                &mut store,
                IdentityKeyEntry {
                    key_id: key_id.clone(),
                    path: Some(path.to_string()),
                    pubkey_ssh: pubkey.to_string(),
                    comment: "custom key".to_string(),
                    created_at: old.created_at,
                },
            )?;
        }
        None => {
            identity_registry::register_entry(
                &mut store,
                IdentityKeyEntry {
                    key_id: key_id.clone(),
                    path: Some(path.to_string()),
                    pubkey_ssh: pubkey.to_string(),
                    comment: "custom key".to_string(),
                    created_at: now_unix(),
                },
            )?;
            // Second key with no default: point the default at the OLDER key
            // so the invariant (multi-key ⇒ explicit default) always holds.
            // The no-bump pin: the effective follower key is unchanged (the
            // fixup is not a switch), so pre-registration page snapshots must
            // stay valid — `bump_if_default_moved` below agrees (same
            // follower identity ⇒ no compensating bump either).
            if store.default_key_id.is_none() && store.keys.len() > 1 {
                let oldest = store
                    .keys
                    .iter()
                    .min_by_key(|k| (k.created_at, k.key_id.clone()))
                    .map(|k| k.key_id.clone())
                    .expect("len > 1");
                identity_registry::set_default_key_no_bump(&mut store, &oldest)?;
            }
        }
    }
    // The pair the settings page wrote mirrors the effective default now.
    obj.insert(
        "identity_custom_key_path".to_string(),
        serde_json::Value::String(path.to_string()),
    );
    obj.insert(
        "identity_custom_key_pubkey".to_string(),
        serde_json::Value::String(pubkey.to_string()),
    );
    mirror_legacy_to_default(cfg, &store);
    bump_if_default_moved(&mut store, pre_effective_default, pre_default_version);
    identity_registry::validate_invariants(&store)?;
    identity_registry::write_store_to_config(cfg, &store);
    Ok(())
}

/// The legacy pair an approval pinned (custom-key clear).
#[derive(serde::Serialize, serde::Deserialize)]
struct PinnedPair {
    path: String,
    pubkey: String,
}

/// Make any change to the effective default identity observable: if the
/// key the world follows moved and no bump has been recorded yet (the
/// mutation path did not go through `set_default_key`), bump the default
/// version. No-op when the identity is unchanged or already bumped.
fn bump_if_default_moved(
    store: &mut identity_registry::RegistryStore,
    pre_effective_default: Option<String>,
    pre_default_version: u64,
) {
    let moved = identity_registry::follower_key_id(store) != pre_effective_default;
    if moved && store.default_version == pre_default_version {
        identity_registry::bump_default_version(store);
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod test_keys {
    use super::*;

    fn public_key(seed: u8) -> ssh_key::PublicKey {
        use ssh_key::public::{Ed25519PublicKey, KeyData};
        ssh_key::PublicKey::new(KeyData::Ed25519(Ed25519PublicKey([seed; 32])), "")
    }

    pub(super) fn pubkey_line(seed: u8) -> String {
        public_key(seed).to_openssh().unwrap()
    }

    pub(super) fn named_public_key(name: &str) -> ssh_key::PublicKey {
        public_key(name.bytes().fold(0u8, u8::wrapping_add))
    }

    pub(super) fn write_plain_key_file(
        dir: &std::path::Path,
        name: &str,
    ) -> (PathBuf, String, PrivateKey) {
        let pair = ssh_key::private::Ed25519Keypair::random(&mut rand_core::OsRng);
        let key = PrivateKey::new(KeypairData::Ed25519(pair), name).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let pubkey = key.public_key().to_openssh().unwrap();
        (path, pubkey, key)
    }

    pub(super) fn write_plain_key(home: &std::path::Path, name: &str) -> PathBuf {
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        write_plain_key_file(&ssh, name).0
    }
}

#[cfg(test)]
mod tests {
    use super::test_keys::{named_public_key, pubkey_line, write_plain_key};
    use super::*;
    use crate::identity_registry::{register_entry, set_binding, IdentityKeyEntry};

    #[test]
    fn nameless_pubkey_line_gains_device_comment() {
        let line = pubkey_line(7);
        let named = pubkey_with_default_comment_impl(line.clone(), Some("demo-notebook".into()));
        assert_eq!(named, format!("{line} demo-notebook"));
        // An explicit comment stays; no platform name keeps the bare line.
        assert_eq!(
            pubkey_with_default_comment_impl(format!("{line} omt@host"), Some("h".into())),
            format!("{line} omt@host")
        );
        assert_eq!(pubkey_with_default_comment_impl(line.clone(), None), line);
    }

    /// 真实行为测试：提示期间默认被切换，提交必须失效（round 9 finding 1/2
    /// —— 走完整 unlock_target 提交段，而不是只操作记录表）。
    #[cfg(unix)]
    #[test]
    fn prompt_record_invalidates_on_default_switch() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let key_path = super::tests::write_encrypted_key(home.path());
            let pem = std::fs::read_to_string(&key_path).unwrap();
            let parsed = ssh_key::PrivateKey::from_openssh(&pem).unwrap();
            let key_id = identity_registry::key_id_from_pubkey(parsed.public_key()).unwrap();
            let entry = IdentityKeyEntry {
                key_id: key_id.clone(),
                path: Some(key_path.display().to_string()),
                pubkey_ssh: parsed.public_key().to_openssh().unwrap(),
                comment: "c".to_string(),
                created_at: 1,
            };
            // 第二把钥匙：keyId 必须是其公钥的派生值（keyId↔公钥不变量）。
            let other_pubkey = pubkey_line(9);
            let other = IdentityKeyEntry {
                key_id: identity_registry::key_id_from_pubkey(
                    &ssh_key::PublicKey::from_openssh(&other_pubkey).unwrap(),
                )
                .unwrap(),
                path: Some("/elsewhere".to_string()),
                pubkey_ssh: other_pubkey,
                comment: "c".to_string(),
                created_at: 1,
            };
            let mut store = RegistryStore::default();
            register_entry(&mut store, entry).unwrap();
            register_entry(&mut store, other).unwrap();
            identity_registry::set_default_key(&mut store, &key_id).unwrap();
            // unlock_target 的提交段读真实配置——先把合成 store 落盘。
            {
                let mut cfg = serde_json::json!({});
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }

            let state = IdentityState::default();
            let target_entry = || {
                TargetKey::Registered(
                    store
                        .keys
                        .iter()
                        .find(|k| k.key_id == key_id)
                        .cloned()
                        .unwrap(),
                )
            };

            // 无变化：正确口令解锁成功，记录被消费（真实登记后按 rid 解锁）。
            {
                record_pending_request(
                    &state,
                    "r1",
                    key_path.clone(),
                    key_id.clone(),
                    store.default_version,
                    RecordedCall::Global {
                        pinned_key_id: None,
                    },
                )
                .unwrap();
                let unlocked = unlock_target(
                    &state,
                    "omt-test-passphrase".to_string(),
                    &target_entry(),
                    UnlockCall::RecordChecked,
                    Some("r1"),
                    crate::config_write_generation(),
                )
                .expect("clean-world unlock must succeed");
                assert!(!unlocked.is_empty());
                assert!(
                    !state.pending_unlocks.lock().unwrap().contains_key("r1"),
                    "record consumed on success"
                );
            }

            // 重新记录后默认切换：提交必须失效。
            record_pending_request(
                &state,
                "r2",
                key_path.clone(),
                key_id.clone(),
                store.default_version,
                RecordedCall::Global {
                    pinned_key_id: None,
                },
            )
            .unwrap();
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                let mut live = identity_registry::read_store(&cfg).unwrap();
                let other_id = identity_registry::key_id_from_pubkey(
                    &ssh_key::PublicKey::from_openssh(&pubkey_line(9)).unwrap(),
                )
                .unwrap();
                identity_registry::set_default_key(&mut live, &other_id).unwrap();
                identity_registry::write_store_to_config(&mut cfg, &live);
                crate::write_config(&cfg).unwrap();
            }
            let err = unlock_target(
                &state,
                "omt-test-passphrase".to_string(),
                &target_entry(),
                UnlockCall::RecordChecked,
                Some("r2"),
                crate::config_write_generation(),
            )
            .unwrap_err();
            assert_eq!(err, "identity_binding_changed", "the stale prompt must die");
        });
    }

    #[test]
    fn key_info_target_follows_the_device_snapshot() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("kA", Some("/keys/default"))).unwrap();
        register_entry(&mut store, key_entry("kB", Some("/keys/bound"))).unwrap();
        identity_registry::set_default_key(&mut store, "kA").unwrap();
        let scope = "AQEBAQEBAQEBAQEBAQEBAQ";
        identity_registry::set_binding(&mut store, scope, "dev-1", "kB").unwrap();
        let version = identity_registry::effective_version(&store, scope, "dev-1");

        // Device snapshot → describes the BOUND key's file.
        let kr = KeyRefParams {
            profile_id: None,
            global: false,
            scope: Some(scope.to_string()),
            device_id: Some("dev-1".to_string()),
            key_id: Some("kB".to_string()),
            binding_version: Some(version),
        };
        let target = resolve_key_info_target(&store, None, Some(&kr)).unwrap();
        assert_eq!(
            target_key_id(&target),
            "kB",
            "the prompt must describe the bound key, not the default"
        );

        // Context-free → implicit default (prompt still renders).
        let target = resolve_key_info_target(&store, None, None).unwrap();
        assert_eq!(target_key_id(&target), "kA");
    }

    #[test]
    fn pending_pin_released_on_fulfillment_shape() {
        // Pin release semantics are covered by auto_pins_are_request_scoped
        // (tombstone on cancel, fresh detection without a pin). This test
        // only guards the field name kept as part of the state contract.
        let state = IdentityState::default();
        assert!(state.pending_unlocks.lock().unwrap().is_empty());
    }

    fn key_entry(key_id: &str, path: Option<&str>) -> IdentityKeyEntry {
        let pubkey_ssh = named_public_key(key_id).to_openssh().unwrap();
        IdentityKeyEntry {
            key_id: key_id.to_string(),
            path: path.map(str::to_string),
            pubkey_ssh,
            comment: "test".to_string(),
            created_at: 1_700_000_000,
        }
    }

    fn make_kref(scope: &str, device: &str) -> Option<KeyRefParams> {
        Some(KeyRefParams {
            profile_id: None,
            global: false,
            scope: Some(scope.to_string()),
            device_id: Some(device.to_string()),
            key_id: None,
            binding_version: None,
        })
    }

    const SCOPE_A: &str = "AAAAAAAAAAAAAAAAAAAAAA";

    // ── resolution & the compat guard (contract §2) ──

    #[test]
    fn context_free_calls_are_refused_while_any_binding_exists() {
        // 旧 omta + 新 native: the frozen matrix refuses context-free
        // identity calls the moment a device override exists — the page
        // cannot know which key is right, so silent default signing is the
        // failure mode this prevents.
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("k1", Some("/k1"))).unwrap();
        set_binding(&mut store, SCOPE_A, "dev-1", "k1").unwrap();

        let err = resolve_target_with(&store, None).unwrap_err();
        assert!(
            err.starts_with("identity_context_required"),
            "unexpected: {err}"
        );
        // The guard is about ANY binding, not just bindings for the caller's
        // (unknown) device.
        let mut other_scope = RegistryStore::default();
        register_entry(&mut other_scope, key_entry("k1", Some("/k1"))).unwrap();
        set_binding(&mut other_scope, "AQEBAQEBAQEBAQEBAQEBAQ", "other", "k1").unwrap();
        assert!(resolve_target_with(&other_scope, None).is_err());
    }

    #[test]
    fn context_free_calls_resolve_the_implicit_key_when_no_binding_exists() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("k1", Some("/k1"))).unwrap();
        assert!(
            matches!(resolve_target_with(&store, None), Ok(TargetKey::Registered(e)) if e.key_id == "k1")
        );

        // Two keys: the default wins for context-free callers.
        register_entry(&mut store, key_entry("k2", Some("/k2"))).unwrap();
        crate::identity_registry::set_default_key(&mut store, "k2").unwrap();
        assert!(
            matches!(resolve_target_with(&store, None), Ok(TargetKey::Registered(e)) if e.key_id == "k2")
        );

        // Empty registry = pure-auto.
        assert!(matches!(
            resolve_target_with(&RegistryStore::default(), None),
            Ok(TargetKey::Auto)
        ));
    }

    #[test]
    fn global_marker_bypasses_the_guard_and_resolves_the_default() {
        // The §1.2 global-identity flows (first pairing, settings, import
        // verification) explicitly mean the default key.
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("k1", Some("/k1"))).unwrap();
        register_entry(&mut store, key_entry("k2", Some("/k2"))).unwrap();
        crate::identity_registry::set_default_key(&mut store, "k2").unwrap();
        set_binding(&mut store, SCOPE_A, "dev-1", "k1").unwrap();

        let global = Some(KeyRefParams {
            profile_id: None,
            global: true,
            scope: None,
            device_id: None,
            key_id: None,
            binding_version: None,
        });
        assert!(matches!(
            resolve_target_with(&store, global.as_ref()),
            Ok(TargetKey::Registered(e)) if e.key_id == "k2"
        ));
    }

    #[test]
    fn context_calls_follow_the_binding_and_validate_the_snapshot() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("k1", Some("/k1"))).unwrap();
        register_entry(&mut store, key_entry("k2", Some("/k2"))).unwrap();
        crate::identity_registry::set_default_key(&mut store, "k1").unwrap();
        let version = set_binding(&mut store, SCOPE_A, "dev-1", "k2").unwrap();

        // Fresh snapshot → the bound key.
        let mut kref = make_kref(SCOPE_A, "dev-1").unwrap();
        kref.key_id = Some("k2".to_string());
        kref.binding_version = Some(version);
        assert!(matches!(
            resolve_target_with(&store, Some(&kref)),
            Ok(TargetKey::Registered(e)) if e.key_id == "k2"
        ));

        // A follower (no binding) resolves the default; the registry view's
        // defaultVersion is what it pins.
        let mut follower = make_kref(SCOPE_A, "dev-2").unwrap();
        follower.binding_version = Some(store.default_version);
        assert!(matches!(
            resolve_target_with(&store, Some(&follower)),
            Ok(TargetKey::Registered(e)) if e.key_id == "k1"
        ));
        // A follower carrying a STALE version (default moved since its read)
        // is refused.
        let mut stale_follower = make_kref(SCOPE_A, "dev-2").unwrap();
        stale_follower.binding_version = Some(store.default_version - 1);
        assert_eq!(
            resolve_target_with(&store, Some(&stale_follower)).unwrap_err(),
            "identity_binding_changed"
        );

        // Stale snapshot → identity_binding_changed.
        let mut stale = kref.clone();
        stale.key_id = Some("k1".to_string());
        stale.binding_version = Some(version);
        assert_eq!(
            resolve_target_with(&store, Some(&stale)).unwrap_err(),
            "identity_binding_changed"
        );

        // A pinned keyId whose effective key vanished from the registry →
        // identity_key_not_found (registry moved under the snapshot).
        let mut ghost = make_kref(SCOPE_A, "dev-1").unwrap();
        ghost.key_id = Some("k2".to_string());
        ghost.binding_version = Some(version);
        let mut damaged = store.clone();
        damaged.keys.retain(|k| k.key_id != "k2");
        assert_eq!(
            resolve_target_with(&damaged, Some(&ghost)).unwrap_err(),
            "identity_key_not_found"
        );
        // A pinned keyId that never existed fails as a binding change (the
        // effective key k2 is registered; ghost != k2).
        let mut alien = make_kref(SCOPE_A, "dev-1").unwrap();
        alien.key_id = Some("ghost".to_string());
        alien.binding_version = Some(version);
        assert_eq!(
            resolve_target_with(&store, Some(&alien)).unwrap_err(),
            "identity_binding_changed"
        );

        // Malformed context → plain error, never a silent fallback.
        assert!(resolve_target_with(
            &store,
            Some(&KeyRefParams {
                profile_id: None,
                global: false,
                scope: None,
                device_id: Some("dev".to_string()),
                key_id: None,
                binding_version: None,
            }),
        )
        .is_err());
    }

    // ── load & publish ──

    /// Issue #18: the per-profile auto key is generated ONCE. A repeat read
    /// (or the loser of a concurrent first read) must return the existing
    /// key instead of truncating it — the server registers the public key.
    #[test]
    fn profile_auto_key_is_never_overwritten() {
        let dir = tempfile::TempDir::new().unwrap();
        let app_key = dir.path().join("identity_ed25519");
        let pub_path = dir.path().join("identity_ed25519.pub");
        let first = ensure_generated_key_at(&app_key, &pub_path).expect("first generation");
        assert_eq!(first, app_key);
        let pem_first = std::fs::read(&app_key).unwrap();
        let pub_first = std::fs::read(&pub_path).unwrap();
        let second = ensure_generated_key_at(&app_key, &pub_path).expect("repeat read");
        assert_eq!(second, app_key);
        assert_eq!(std::fs::read(&app_key).unwrap(), pem_first, "private key was rewritten");
        assert_eq!(std::fs::read(&pub_path).unwrap(), pub_first, "public key was rewritten");

        // An existing (even unparsable) key file is returned untouched: the
        // load path reports the error instead of silently replacing the key.
        let custom = dir.path().join("custom");
        std::fs::write(&custom, b"not a key").unwrap();
        assert_eq!(
            ensure_generated_key_at(&custom, &dir.path().join("custom.pub")),
            Some(custom.clone())
        );
        assert_eq!(std::fs::read(&custom).unwrap(), b"not a key");
    }

    #[test]
    fn explicit_entry_loads_and_a_swapped_file_stops_signing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_plain_key(dir.path(), "custom");
        let pem = std::fs::read_to_string(&path).unwrap();
        let confirmed = ssh_key::PrivateKey::from_openssh(&pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();
        let key_id = identity_registry::key_id_from_pubkey(
            ssh_key::PrivateKey::from_openssh(&pem)
                .unwrap()
                .public_key(),
        )
        .unwrap();
        let entry = IdentityKeyEntry {
            key_id,
            path: Some(path.display().to_string()),
            pubkey_ssh: confirmed,
            comment: "c".to_string(),
            created_at: 1,
        };

        let state = IdentityState::default();
        let (published_id, pubkey) =
            load_and_publish(&state, &path, Some(&entry)).expect("the confirmed key loads");
        assert_eq!(published_id, entry.key_id);
        assert_eq!(pubkey, entry.pubkey_ssh);
        assert!(state.slots.lock().unwrap()[&entry.key_id]
            .signing_key
            .is_some());

        // Swap the file for a DIFFERENT key at the same path → drift refusal.
        let swapped = write_plain_key(dir.path(), "swapped");
        std::fs::copy(&swapped, &path).unwrap();
        let fresh_state = IdentityState::default();
        let err = load_and_publish(&fresh_state, &path, Some(&entry)).unwrap_err();
        assert!(err.starts_with("identity_key_changed"), "unexpected: {err}");
        assert!(fresh_state.slots.lock().unwrap().is_empty());
    }

    #[test]
    fn cache_hit_does_not_re_read_the_file() {
        // #227 semantics: a cached key always IS the confirmed key; a file
        // swapped after loading only affects the NEXT cold load.
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_plain_key(dir.path(), "k");
        let pem = std::fs::read_to_string(&path).unwrap();
        let key_id = identity_registry::key_id_from_pubkey(
            ssh_key::PrivateKey::from_openssh(&pem)
                .unwrap()
                .public_key(),
        )
        .unwrap();
        let pem_pub = ssh_key::PrivateKey::from_openssh(&pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();
        let entry = IdentityKeyEntry {
            key_id: key_id.clone(),
            path: Some(path.display().to_string()),
            pubkey_ssh: pem_pub,
            comment: "c".to_string(),
            created_at: 1,
        };
        let state = IdentityState::default();
        load_and_publish(&state, &path, Some(&entry)).unwrap();

        // Swap the file AND corrupt the entry — the cache hit must win
        // without re-reading either.
        let mut stale_entry = entry.clone();
        stale_entry.pubkey_ssh = "ssh-ed25519 AAAA_corrupt".to_string();
        let swapped = write_plain_key(dir.path(), "swapped");
        std::fs::copy(&swapped, &path).unwrap();
        let (hit_id, hit_pubkey) =
            load_and_publish(&state, &path, Some(&stale_entry)).expect("cache hit");
        assert_eq!(hit_id, key_id);
        assert_eq!(state.slots.lock().unwrap()[&key_id].pubkey_ssh, hit_pubkey);
    }

    #[test]
    fn an_entry_whose_keyid_diverges_from_the_file_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_plain_key(dir.path(), "k");
        let pem = std::fs::read_to_string(&path).unwrap();
        let pubkey = ssh_key::PrivateKey::from_openssh(&pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();
        // Real public key, wrong keyId — the registry row claims a key the
        // file does not hold.
        let entry = key_entry("k_stale", Some(&path.display().to_string()));
        let entry = IdentityKeyEntry {
            pubkey_ssh: pubkey,
            ..entry
        };
        let state = IdentityState::default();
        let err = load_and_publish(&state, &path, Some(&entry)).unwrap_err();
        assert!(err.starts_with("identity_key_changed"), "unexpected: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn auto_path_generates_under_isolated_home() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let state = IdentityState::default();
            let (key_id, pubkey) =
                ensure_loaded_once(&state, &TargetKey::Auto).expect("auto key generated");
            let app_key = home.path().join(".ssh").join("id_ecdsa_omt");
            assert!(app_key.exists());
            assert!(pubkey.starts_with("ecdsa-sha2-nistp384 "));
            let slot = state.slots.lock().unwrap().get(&key_id).cloned().unwrap();
            assert_eq!(slot.path.as_deref(), Some(app_key.as_path()));
            assert_eq!(slot.pubkey_ssh, pubkey);
            assert!(
                slot.last_user_unlock_at.is_none(),
                "cold load is not an interactive unlock"
            );
        });
    }

    // ── unlock ──

    pub(crate) fn write_encrypted_key(home: &std::path::Path) -> PathBuf {
        let key_path = home.join(".ssh").join("id_ed25519_omt");
        std::fs::create_dir_all(key_path.parent().unwrap()).unwrap();
        use rand_core::OsRng;
        let keypair = ssh_key::private::Ed25519Keypair::random(&mut OsRng);
        let plain = PrivateKey::new(KeypairData::Ed25519(keypair), "omt227-test").unwrap();
        let encrypted = plain
            .encrypt(&mut OsRng, "omt-test-passphrase")
            .expect("test key encryption");
        encrypted
            .write_openssh_file(&key_path, LineEnding::LF)
            .expect("write encrypted test key");
        key_path
    }

    #[cfg(unix)]
    #[test]
    fn unlock_publishes_the_slot_and_sets_both_stamps() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let key_path = super::tests::write_encrypted_key(home.path());
            let pem = std::fs::read_to_string(&key_path).unwrap();
            let parsed = ssh_key::PrivateKey::from_openssh(&pem).unwrap();
            // NOTE: parsed from the ENCRYPTED file, the public key line has
            // NO comment (the comment lives in the encrypted section). The
            // registry entry therefore stores the comment-less line.
            let pubkey = parsed.public_key().to_openssh().unwrap();
            let key_id = identity_registry::key_id_from_pubkey(parsed.public_key()).unwrap();
            let entry = IdentityKeyEntry {
                key_id: key_id.clone(),
                path: Some(key_path.display().to_string()),
                pubkey_ssh: pubkey.clone(),
                comment: "c".to_string(),
                created_at: 1,
            };
            let store = {
                let mut s = RegistryStore::default();
                register_entry(&mut s, entry).unwrap();
                s
            };
            // unlock_target's commit section re-reads the REAL config under
            // the temped HOME — persist the synthetic store first, or the
            // re-check sees an empty registry and refuses.
            {
                let mut cfg = serde_json::json!({});
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }

            let state = IdentityState::default();
            // Wrong passphrase classifies like the single-key era.
            let err = unlock_with_store(&state, "wrong".to_string(), &store, None).unwrap_err();
            assert_eq!(err, "passphrase_invalid");

            let unlocked = unlock_with_store(
                &state,
                "omt-test-passphrase".to_string(),
                &store,
                Some(&key_id),
            )
            .expect("correct passphrase unlocks");
            // The decrypted key's public line CARRIES the comment — unlock
            // returns the live line; the entry keeps the comment-less one.
            // Both describe the same key (checked by keyId inside).
            let decrypted = ssh_key::PrivateKey::from_openssh(
                std::fs::read_to_string(&key_path).unwrap().as_str(),
            )
            .unwrap()
            .decrypt("omt-test-passphrase")
            .unwrap();
            assert_eq!(unlocked, decrypted.public_key().to_openssh().unwrap());
            let slot = state.slots.lock().unwrap().get(&key_id).cloned().unwrap();
            assert!(slot.signing_key.is_some());
            assert!(slot.unlocked_at.is_some());
            assert!(
                slot.last_user_unlock_at.is_some(),
                "unlock IS the interactive refresh"
            );
        });
    }

    #[test]
    fn unlock_refuses_unknown_key_ids() {
        let state = IdentityState::default();
        let store = {
            let mut s = RegistryStore::default();
            register_entry(&mut s, key_entry("k1", Some("/nonexistent"))).unwrap();
            s
        };
        assert_eq!(
            unlock_with_store(&state, "any".to_string(), &store, Some("ghost")).unwrap_err(),
            "identity_key_not_found"
        );
    }

    /// `unlock_identity_inner` with the store injected — the command wrapper
    /// reads the real config; tests supply a synthetic registry.
    fn unlock_with_store(
        state: &IdentityState,
        passphrase: String,
        store: &RegistryStore,
        key_id: Option<&str>,
    ) -> Result<String, String> {
        let target = match key_id {
            Some(id) => {
                let entry = store
                    .keys
                    .iter()
                    .find(|k| k.key_id == id)
                    .cloned()
                    .ok_or("identity_key_not_found")?;
                TargetKey::Registered(entry)
            }
            None => {
                if !store.bindings.is_empty() {
                    return Err("identity_context_required: gated".to_string());
                }
                resolve_implicit_target(store)?
            }
        };
        let call = if key_id.is_some() {
            UnlockCall::BareKeyId
        } else {
            UnlockCall::LegacyImplicit {
                default_version: store.default_version,
            }
        };
        unlock_target(
            state,
            passphrase,
            &target,
            call,
            None,
            crate::config_write_generation(),
        )
    }

    // ── high-risk idle gate (contract §4) ──

    #[test]
    fn high_risk_gate_only_fires_on_a_stale_interactive_stamp() {
        let state = IdentityState::default();
        let key_id = "k1".to_string();
        {
            let mut slots = state.slots.lock().unwrap();
            let slot = slots.entry(key_id.clone()).or_default();
            slot.signing_key = Some(IdentitySigningKey::Ed25519(SigningKey::from_bytes(
                &[3u8; 32],
            )));
            slot.path = Some(PathBuf::from("/k1"));
            // Background signing refreshed the plain stamp but the user has
            // NEVER interactively unlocked → the gate lets the confirm
            // window (or the passphrase prompt) handle it.
            slot.unlocked_at = Some(std::time::Instant::now());
        }
        let target = TargetKey::Registered(key_entry("k1", Some("/k1")));
        assert!(user_unlock_stale_for(&state, &target).is_none());

        // A fresh interactive stamp passes.
        state
            .slots
            .lock()
            .unwrap()
            .get_mut(&key_id)
            .unwrap()
            .last_user_unlock_at = Some(std::time::Instant::now());
        assert!(user_unlock_stale_for(&state, &target).is_none());

        // A stale one refuses AND drops the cached key.
        state
            .slots
            .lock()
            .unwrap()
            .get_mut(&key_id)
            .unwrap()
            .last_user_unlock_at = Some(
            std::time::Instant::now() - std::time::Duration::from_secs(IDENTITY_IDLE_LOCK_SECS + 1),
        );
        assert!(user_unlock_stale_for(&state, &target).is_some());
        assert!(state.slots.lock().unwrap()[&key_id].signing_key.is_none());
    }

    // ── custom-key apply (registry mirror + legacy pair) ──

    #[test]
    fn confirmed_custom_key_apply_writes_registry_and_legacy_pair() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_plain_key(dir.path(), "custom");
        let pem = std::fs::read_to_string(&path).unwrap();
        let pubkey = ssh_key::PrivateKey::from_openssh(&pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();

        let mut cfg = serde_json::json!({});
        write_identity_key_entry_to_config(
            &mut cfg,
            &serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": path.display().to_string(), "pubkey": pubkey }),
        )
        .unwrap();
        // Legacy pair kept for native-downgrade coherence (contract §3)…
        assert_eq!(cfg["identity_custom_key_path"], path.display().to_string());
        // …and the registry holds the explicit entry.
        let store = identity_registry::read_store(&cfg).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(store.keys[0].pubkey_ssh, pubkey);
        assert_eq!(store.default_key_id, None, "single key = implicit default");

        // A second registration with an explicit default already set keeps
        // the invariant; the default does not move silently.
        let other = write_plain_key(dir.path(), "other");
        let other_pem = std::fs::read_to_string(&other).unwrap();
        let other_pub = ssh_key::PrivateKey::from_openssh(&other_pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();
        let mut cfg2 = cfg.clone();
        let mut pre = identity_registry::read_store(&cfg2).unwrap();
        crate::identity_registry::set_default_key(&mut pre, store.keys[0].key_id.as_str()).unwrap();
        identity_registry::write_store_to_config(&mut cfg2, &pre);
        write_identity_key_entry_to_config(
            &mut cfg2,
            &serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": other.display().to_string(), "pubkey": other_pub }),
        )
        .unwrap();
        let store2 = identity_registry::read_store(&cfg2).unwrap();
        assert_eq!(store2.keys.len(), 2);
        assert!(identity_registry::validate_invariants(&store2).is_ok());
    }

    #[test]
    fn confirmed_custom_key_clear_removes_pair_and_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = write_plain_key(dir.path(), "custom");
        let pem = std::fs::read_to_string(&path).unwrap();
        let pubkey = ssh_key::PrivateKey::from_openssh(&pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": path.display().to_string(),
            "identity_custom_key_pubkey": pubkey,
        });
        // Migrate first (registry holds the entry at that path).
        assert!(matches!(
            migrate_legacy_custom_key(&mut cfg).unwrap(),
            crate::identity_registry::MigrationOutcome::Migrated { .. }
        ));
        let store = identity_registry::read_store(&cfg).unwrap();
        let migrated_key_id = store.keys[0].key_id.clone();
        // Payload shape = what identity_custom_key_clear pins: the entry id
        // plus the whole old state (pair, default version, follower).
        write_identity_key_entry_to_config(
            &mut cfg,
            &serde_json::json!({
                "clear": true,
                "keyId": migrated_key_id,
                "pinnedPair": { "path": path.display().to_string(), "pubkey": pubkey },
                "pinnedDefaultVersion": store.default_version,
                "pinnedFollower": identity_registry::follower_key_id(&store),
            }),
        )
        .unwrap();
        assert!(cfg.get("identity_custom_key_path").is_none());
        assert_eq!(identity_registry::read_store(&cfg).unwrap().keys.len(), 0);
    }

    #[test]
    fn apply_refuses_a_vanished_payload_file() {
        let mut cfg = serde_json::json!({});
        let err = write_identity_key_entry_to_config(
            &mut cfg,
            &serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": "/definitely/missing/key", "pubkey": "ssh-ed25519 AAAA" }),
        )
        .unwrap_err();
        assert!(err.contains("vanished"), "unexpected: {err}");
    }

    /// codex round 2: the post-approval re-read of the approved file is the
    /// bounded one. It runs under the config write lock, so a FIFO (no
    /// writer → a plain read blocks forever) or a file that grew past the cap
    /// must be refused at once. The worker thread + deadline turns a
    /// regression back to the plain read into a failure, not a hung test.
    #[cfg(unix)]
    #[test]
    fn apply_rechecks_the_approved_file_with_a_bounded_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let fifo = dir.path().join("fifo");
        let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let payload = serde_json::json!({ "path": fifo.to_str().unwrap(), "pubkey": "ssh-ed25519 AAAA" });
        std::thread::spawn(move || {
            let out = write_identity_key_entry_to_config(&mut serde_json::json!({}), &payload)
                .map(|_| ())
                .unwrap_err();
            let _ = tx.send(out);
        });
        let err = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the apply must not block on a FIFO");
        assert!(err.contains("unusable before apply"), "unexpected: {err}");
        assert!(err.contains("not a regular file"), "unexpected: {err}");

        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'a'; KEY_FILE_MAX_BYTES as usize + 1]).unwrap();
        let err = write_identity_key_entry_to_config(
            &mut serde_json::json!({}),
            &serde_json::json!({ "path": big.to_str().unwrap(), "pubkey": "ssh-ed25519 AAAA" }),
        )
        .unwrap_err();
        assert!(err.contains("too large"), "unexpected: {err}");
    }

    /// codex round 2: the legacy-pair migration reads the path an OLD config
    /// stored through the same bounded reader (it too can run under the
    /// config write lock).
    #[test]
    fn legacy_migration_reads_the_key_file_with_a_bounded_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'a'; KEY_FILE_MAX_BYTES as usize + 1]).unwrap();
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": big.to_str().unwrap(),
            "identity_custom_key_pubkey": "ssh-ed25519 AAAA",
        });
        let outcome = migrate_legacy_custom_key(&mut cfg).unwrap();
        assert!(
            matches!(
                outcome,
                identity_registry::MigrationOutcome::LegacyUnavailable { ref reason } if reason.contains("too large")
            ),
            "{outcome:?}"
        );
        assert!(cfg.get("identity_keys").is_none(), "an unreadable pair never migrates");
    }

    // ── binding confirm apply (state-guarded, version-bumping) ──

    fn binding_payload(
        op: &str,
        scope: &str,
        device: &str,
        key: &str,
        old_key: serde_json::Value,
        old_version: u64,
    ) -> serde_json::Value {
        serde_json::json!({
            "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
            "op": op,
            "scope": scope,
            "deviceId": device,
            "keyId": key,
            "oldKey": old_key,
            "oldVersion": old_version,
        })
    }

    #[test]
    fn binding_apply_set_and_clear_round_trip() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("k1", Some("/k1"))).unwrap();
        register_entry(&mut store, key_entry("k2", Some("/k2"))).unwrap();

        // Fresh set: old state = unbound (oldKey null, version 0).
        // Mirrors apply_confirmed_binding_change's store half (the full fn
        // reads the real config; the store logic is exercised here).
        let (live_key, live_version) =
            identity_registry::effective_binding(&store, SCOPE_A, "dev-1");
        assert!(live_key.is_none() && live_version == 0);
        let version = identity_registry::set_binding(&mut store, SCOPE_A, "dev-1", "k2").unwrap();
        assert_eq!(version, 1);

        // Replace with a stale view of the world → the guard trips.
        let (live_key, live_version) =
            identity_registry::effective_binding(&store, SCOPE_A, "dev-1");
        assert_eq!(live_key.as_deref(), Some("k2"));
        assert_eq!(live_version, version);
        let stale = binding_payload(
            "set",
            SCOPE_A,
            "dev-1",
            "k1",
            serde_json::json!("k2"),
            version - 1,
        );
        let (_, snapshot_version) = identity_registry::effective_binding(&store, SCOPE_A, "dev-1");
        assert_ne!(
            stale["oldVersion"].as_u64().unwrap(),
            snapshot_version,
            "the stale payload must not match the live version"
        );

        // Clear bumps past the set even though the entry disappears.
        let cleared = identity_registry::clear_binding(&mut store, SCOPE_A, "dev-1").unwrap();
        assert_eq!(cleared, version + 1);
        let (_, scope_version) = identity_registry::effective_binding(&store, SCOPE_A, "dev-1");
        let _ = scope_version;
        // Re-set to k1: its version continues forward (A→B→A safe).
        let again = identity_registry::set_binding(&mut store, SCOPE_A, "dev-1", "k1").unwrap();
        assert_eq!(again, cleared + 1);
    }
}

#[cfg(test)]
mod apply_tests {
    use super::test_keys::{named_public_key, write_plain_key_file};
    use super::*;
    use crate::identity_registry::{register_entry, IdentityKeyEntry};

    // codex B2-a review: the first-round suite exercised the store helpers
    // directly and skipped the REAL apply path. These drive
    // apply_confirmed_binding_change against an actual config file.

    /// The REAL derived keyId for a fixture name — fixtures must satisfy
    /// the keyId↔public-key invariant like production data does.
    fn kid(name: &str) -> String {
        identity_registry::key_id_from_pubkey(&named_public_key(name)).unwrap()
    }

    fn key_entry(name: &str, path: &str) -> IdentityKeyEntry {
        let key = named_public_key(name);
        IdentityKeyEntry {
            key_id: identity_registry::key_id_from_pubkey(&key).unwrap(),
            path: Some(path.to_string()),
            pubkey_ssh: key.to_openssh().unwrap(),
            comment: "t".to_string(),
            created_at: 1,
        }
    }

    fn write_config_at_home(home: &std::path::Path, cfg: &serde_json::Value) {
        let dir = home.join(".config").join("oh-my-term");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("desktop.json"),
            serde_json::to_string_pretty(cfg).unwrap(),
        )
        .unwrap();
    }

    fn read_config_from_home(home: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(home.join(".config").join("oh-my-term").join("desktop.json"))
                .unwrap(),
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn real_apply_set_guard_and_clear_round_trip() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let mut store = RegistryStore::default();
            register_entry(&mut store, key_entry("kA", "/kA")).unwrap();
            register_entry(&mut store, key_entry("kB", "/kB")).unwrap();
            identity_registry::set_default_key(&mut store, &kid("kA")).unwrap();
            write_config_at_home(home.path(), &serde_json::json!({}));
            // Seed THROUGH the real store so counters/versions are the
            // committed ones.
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }
            let scope = "AQEBAQEBAQEBAQEBAQEBAQ";
            let (eff_key, eff_version) =
                identity_registry::effective_binding(&store, scope, "dev-1");

            // First bind: oldBinding null + oldEffective (kA, v). Approve.
            // Payload shape = exactly what identity_device_binding_set
            // prepares (nested target with the pinned full public key).
            let payload = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "set", "scope": scope, "deviceId": "dev-1",
                "target": { "keyId": kid("kB"), "pubkey": store.keys.iter().find(|k| k.key_id == kid("kB")).unwrap().pubkey_ssh },
                "oldBinding": serde_json::Value::Null,
                "oldEffective": { "keyId": eff_key, "version": eff_version },
            });
            apply_confirmed_binding_change(&payload)
                .expect("a first bind against the state the approval showed must apply");
            let after = identity_registry::read_store(&read_config_from_home(home.path())).unwrap();
            let (bound_key, bound_version) =
                identity_registry::effective_binding(&after, scope, "dev-1");
            assert_eq!(bound_key.as_deref(), Some(kid("kB").as_str()));
            assert!(bound_version > eff_version);

            // Replaying the SAME approval (double-consume) must refuse.
            assert_eq!(
                apply_confirmed_binding_change(&payload).unwrap_err(),
                "identity_binding_changed since confirmation; retry"
            );

            // Clear with a STALE oldEffective (world moved) must refuse.
            let stale_clear = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "clear", "scope": scope, "deviceId": "dev-1",
                "oldBinding": { "keyId": kid("kB"), "version": bound_version - 1 },
                "oldEffective": { "keyId": eff_key, "version": eff_version },
            });
            assert_eq!(
                apply_confirmed_binding_change(&stale_clear).unwrap_err(),
                "identity_binding_changed since confirmation; retry"
            );
            // The refused apply wrote NOTHING.
            assert_eq!(
                identity_registry::read_store(&read_config_from_home(home.path()))
                    .unwrap()
                    .bindings
                    .len(),
                1,
                "a refused apply must never persist"
            );

            // Fresh clear approval applies.
            let (eff_key2, eff_version2) =
                identity_registry::effective_binding(&after, scope, "dev-1");
            let fresh_clear = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "clear", "scope": scope, "deviceId": "dev-1",
                "oldBinding": { "keyId": kid("kB"), "version": bound_version },
                "oldEffective": { "keyId": eff_key2, "version": eff_version2 },
            });
            apply_confirmed_binding_change(&fresh_clear).unwrap();
            let cleared =
                identity_registry::read_store(&read_config_from_home(home.path())).unwrap();
            assert!(cleared.bindings.get(scope).is_none());
            // The following state it re-enters is re-versioned above v_before.
            let (_, v_follow) = identity_registry::effective_binding(&cleared, scope, "dev-1");
            assert!(
                v_follow > eff_version,
                "clear must re-version the follow state"
            );
        });
    }

    /// The approval pinned the TARGET's full public key: an entry whose key
    /// was swapped between prepare and approval must fail the apply (round 2
    /// finding 6/7 — keyId alone is an index, not the identity).
    #[test]
    fn real_apply_refuses_swapped_target_key() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let mut store = RegistryStore::default();
            register_entry(&mut store, key_entry("kA", "/kA")).unwrap();
            register_entry(&mut store, key_entry("kB", "/kB")).unwrap();
            identity_registry::set_default_key(&mut store, &kid("kA")).unwrap();
            write_config_at_home(home.path(), &serde_json::json!({}));
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }
            let scope = "AQEBAQEBAQEBAQEBAQEBAQ";
            let (eff_key, eff_version) =
                identity_registry::effective_binding(&store, scope, "dev-1");
            let pubkey_of = |id: &str, s: &RegistryStore| {
                s.keys
                    .iter()
                    .find(|k| k.key_id == id)
                    .unwrap()
                    .pubkey_ssh
                    .clone()
            };

            // Target names kB but pins kA's key material → refused.
            let swapped = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "set", "scope": scope, "deviceId": "dev-1",
                "target": { "keyId": kid("kB"), "pubkey": pubkey_of(&kid("kA"), &store) },
                "oldBinding": serde_json::Value::Null,
                "oldEffective": { "keyId": eff_key, "version": eff_version },
            });
            assert_eq!(
                apply_confirmed_binding_change(&swapped).unwrap_err(),
                "identity_binding_changed since confirmation; retry"
            );

            // The honest payload (kB pinned to kB's own key) applies.
            let honest = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "set", "scope": scope, "deviceId": "dev-1",
                "target": { "keyId": kid("kB"), "pubkey": pubkey_of(&kid("kB"), &store) },
                "oldBinding": serde_json::Value::Null,
                "oldEffective": { "keyId": eff_key, "version": eff_version },
            });
            apply_confirmed_binding_change(&honest).expect("honest payload must apply");
        });
    }

    /// Round 13: 登记请求的 fingerprint 也要做登记公钥校验——记录路径上的
    /// 文件被换后，带 requestId 的描述必须报 identity_key_changed；
    /// PureAuto 记录（空 target）保持固定路径描述。
    #[test]
    fn fingerprint_live_request_detects_drifted_registered_file() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let key_path = super::tests::write_encrypted_key(home.path());
            let pem = std::fs::read_to_string(&key_path).unwrap();
            let parsed = ssh_key::PrivateKey::from_openssh(&pem).unwrap();
            let key_id = identity_registry::key_id_from_pubkey(parsed.public_key()).unwrap();
            let entry = IdentityKeyEntry {
                key_id: key_id.clone(),
                path: Some(key_path.display().to_string()),
                pubkey_ssh: parsed.public_key().to_openssh().unwrap(),
                comment: "c".to_string(),
                created_at: 1,
            };
            let mut store = RegistryStore::default();
            register_entry(&mut store, entry).unwrap();
            identity_registry::set_default_key(&mut store, &key_id).unwrap();
            let mut cfg = serde_json::json!({});
            identity_registry::write_store_to_config(&mut cfg, &store);
            write_config_at_home(home.path(), &cfg);

            // 真实加密读取失败 → 按命令层的登记方式（同一失败字段、同一
            // 入口 record_pending_request）建请求，而非手填记录。
            let state = IdentityState::default();
            let fail =
                resolve_and_load(&state, None).expect_err("encrypted key must demand a passphrase");
            assert!(
                fail.error.starts_with("passphrase_required"),
                "unexpected: {}",
                fail.error
            );
            assert_eq!(fail.path, key_path);
            assert_eq!(fail.target_key_id, key_id);
            record_pending_request(
                &state,
                "req-drift",
                fail.path.clone(),
                fail.target_key_id.clone(),
                fail.default_version,
                fail.call.clone(),
            )
            .unwrap();

            // 未漂移：描述的就是登记的 A。
            let fp_a = fingerprint_for(&state, None, Some("req-drift"))
                .expect("encrypted file still exposes its pubkey header");
            let parsed_a = parsed.public_key();
            assert_eq!(
                fp_a,
                parsed_a.fingerprint(ssh_key::HashAlg::Sha256).to_string()
            );

            // 记录路径上的文件被换成 B（同为加密钥）：描述必须报漂移。
            use rand_core::OsRng;
            let swapped = ssh_key::PrivateKey::new(
                KeypairData::Ed25519(ssh_key::private::Ed25519Keypair::random(&mut OsRng)),
                "swapped",
            )
            .unwrap()
            .encrypt(&mut OsRng, "other-pass")
            .unwrap();
            std::fs::write(
                &key_path,
                swapped
                    .to_openssh(ssh_key::LineEnding::LF)
                    .unwrap()
                    .as_bytes(),
            )
            .unwrap();
            let err = fingerprint_for(&state, None, Some("req-drift")).unwrap_err();
            assert!(err.starts_with("identity_key_changed"), "unexpected: {err}");

            // 对照：PureAuto 记录（空 target）保持固定路径描述，不查登记表。
            record_pending_request(
                &state,
                "req-pure-auto",
                key_path.clone(),
                String::new(),
                store.default_version,
                RecordedCall::LegacyImplicit,
            )
            .unwrap();
            let fp_b = fingerprint_for(&state, None, Some("req-pure-auto"))
                .expect("pure-auto record describes the file it pinned");
            assert_eq!(
                fp_b,
                swapped
                    .public_key()
                    .fingerprint(ssh_key::HashAlg::Sha256)
                    .to_string(),
                "pure-auto record must describe exactly the file it pinned"
            );
        });
    }

    /// Step-3 commit ②：每个成功改写身份配置的命令都必须广播
    /// identity-registry-changed（无载荷刷新信号）。反射钉住调用点，
    /// 防止未来新增变更路径时漏发（多窗口凭此及时失效旧快照）。
    #[test]
    fn identity_registry_mutations_notify_windows() {
        let src = include_str!("identity.rs");
        for cmd in [
            "identity_device_binding_set",
            "identity_device_binding_clear",
            "identity_default_key_set",
            "identity_custom_key_set",
            "identity_custom_key_clear",
        ] {
            let start = src
                .find(&format!("pub async fn {cmd}"))
                .unwrap_or_else(|| panic!("{cmd} not found"));
            let body = &src[start..];
            let end = body.find("\n/// ").unwrap_or(body.len());
            let body = &body[..end];
            assert!(
                body.contains("notify_identity_registry_changed(&app, "),
                "{cmd} must notify windows after a successful mutation"
            );
        }
    }

    /// Round-12 finding 2: fingerprint 冷读登记目标时必须校验文件仍持有登记
    /// 公钥——文件被换后描述身份报 identity_key_changed，而不是悄悄返回新钥。
    #[test]
    fn fingerprint_cold_read_detects_drifted_registered_file() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (path_a, pub_a, _ka) = write_plain_key_file(&dir, "a.key");
            let (_pb, _pub_b, kb) = write_plain_key_file(&dir, "b.key");
            let entry = IdentityKeyEntry {
                key_id: identity_registry::key_id_from_pubkey(
                    &ssh_key::PublicKey::from_openssh(&pub_a).unwrap(),
                )
                .unwrap(),
                path: Some(path_a.display().to_string()),
                pubkey_ssh: pub_a.clone(),
                comment: "c".to_string(),
                created_at: 1,
            };
            let mut store = RegistryStore::default();
            register_entry(&mut store, entry).unwrap();
            let mut cfg = serde_json::json!({});
            identity_registry::write_store_to_config(&mut cfg, &store);
            write_config_at_home(home.path(), &cfg);

            let state = IdentityState::default();

            // 未漂移：描述的就是登记的 A。
            let fp_a = fingerprint_for(&state, None, None).expect("plain registered key");
            let parsed_a = ssh_key::PublicKey::from_openssh(&pub_a).unwrap();
            assert_eq!(
                fp_a,
                parsed_a.fingerprint(ssh_key::HashAlg::Sha256).to_string()
            );

            // 文件被换成 B：冷读必须报 identity_key_changed。
            std::fs::write(
                &path_a,
                kb.to_openssh(ssh_key::LineEnding::LF).unwrap().as_bytes(),
            )
            .unwrap();
            let err = fingerprint_for(&state, None, None).unwrap_err();
            assert!(err.starts_with("identity_key_changed"), "unexpected: {err}");
        });
    }

    /// Round-12 finding 3: Auto 描述与加载共用文件选择顺序——高优先级候选
    /// 存在但未缓存时，不得回落到低优先级文件的缓存槽。
    #[test]
    fn fingerprint_auto_cache_cannot_shadow_higher_priority_file() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
            let low = write_plain_key_file(&home.path().join(".ssh"), "id_ed25519").0;
            let (_high, pub_high, _kh) =
                write_plain_key_file(&home.path().join(".ssh"), "id_ed25519_omt");
            let pub_low = std::fs::read_to_string(&low)
                .unwrap()
                .parse::<ssh_key::PrivateKey>()
                .unwrap()
                .public_key()
                .to_openssh()
                .unwrap();

            // 低优先级文件已加载缓存；高优先级文件存在但从未加载。
            let state = IdentityState::default();
            let low_id = identity_registry::key_id_from_pubkey(
                &ssh_key::PublicKey::from_openssh(&pub_low).unwrap(),
            )
            .unwrap();
            // 缓存槽必须是真实可签名状态——否则旧代码（扫任意候选缓存）
            // 也会过滤掉它，测试失去回归力。
            let low_key = std::fs::read_to_string(&low)
                .unwrap()
                .parse::<ssh_key::PrivateKey>()
                .unwrap();
            let low_priv = low_key.key_data().ed25519().unwrap().private.to_bytes();
            let low_signing = SigningKey::from_bytes(&low_priv);
            state.slots.lock().unwrap().insert(
                low_id,
                KeySlot {
                    signing_key: Some(IdentitySigningKey::Ed25519(low_signing)),
                    path: Some(low.clone()),
                    pubkey_ssh: pub_low.clone(),
                    ..Default::default()
                },
            );

            let fp = fingerprint_for(&state, None, None).expect("must describe the live file");
            let parsed_high = ssh_key::PublicKey::from_openssh(&pub_high).unwrap();
            assert_eq!(
                fp,
                parsed_high
                    .fingerprint(ssh_key::HashAlg::Sha256)
                    .to_string(),
                "cache of the lower-priority file must not shadow the file load would pick"
            );
        });
    }

    /// Round-12 finding 1: 描述性读取走带锁的 current_store——首次读到
    /// legacy 配置时在锁内完成迁移并写回，而不是无锁整体覆盖。
    #[test]
    fn fingerprint_migrates_legacy_pair_under_lock_and_describes_it() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (path, _pub, _k) = write_plain_key_file(&dir, "legacy.key");
            write_config_at_home(
                home.path(),
                &serde_json::json!({
                    "identity_custom_key_path": path.display().to_string(),
                    "identity_custom_key_pubkey": _pub,
                }),
            );

            let state = IdentityState::default();
            let fp = fingerprint_for(&state, None, None).expect("legacy pair must describe");
            assert!(fp.starts_with("SHA256:"), "unexpected: {fp}");

            // 迁移必须落盘：registry 键就位（legacy 字段按契约保留给降级
            // 二进制，见 migrate_legacy_custom_key 规则 1）。
            let cfg = read_config_from_home(home.path());
            let keys = cfg
                .get("identity_keys")
                .and_then(|v| v.as_array())
                .expect("migration must persist through the locked read");
            assert_eq!(keys.len(), 1);
        });
    }

    /// A file swap on the DEFAULT key must be version-observable: the
    /// A→B→A round trip must never re-validate an old (A, v0) snapshot
    /// (codex round 3, finding 2).
    #[test]
    fn custom_apply_replace_is_version_observable() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (fpath, _pub_a, key_a) = write_plain_key_file(&dir, "k.bin");
            let (_p2, _pub_b_unused, key_b) = write_plain_key_file(&dir, "b.bin");
            // The replacement key's FULL public key is what the approval pins.
            let pub_b = key_b.public_key().to_openssh().unwrap();

            let mut store = RegistryStore::default();
            register_entry(
                &mut store,
                IdentityKeyEntry {
                    key_id: identity_registry::key_id_from_pubkey(key_a.public_key()).unwrap(),
                    path: Some(fpath.display().to_string()),
                    pubkey_ssh: key_a.public_key().to_openssh().unwrap(),
                    comment: "t".into(),
                    created_at: 1,
                },
            )
            .unwrap();
            let key_a_id = store.keys[0].key_id.clone();
            identity_registry::set_default_key(&mut store, &key_a_id).unwrap();
            write_config_at_home(home.path(), &serde_json::json!({}));
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }
            let v0 = store.default_version;

            // THE FILE NOW HOLDS B: the approved replace re-points the
            // default at B and MUST bump.
            {
                let pem_b = key_b.to_openssh(ssh_key::LineEnding::LF).unwrap();
                std::fs::write(&fpath, pem_b.as_bytes()).unwrap();
            }
            apply_confirmed_identity_key_path(
                &IdentityState::default(),
                &serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": fpath.display().to_string(), "pubkey": pub_b }),
            )
            .expect("approved replace must apply");
            let after = identity_registry::read_store(&read_config_from_home(home.path())).unwrap();
            assert_ne!(after.default_key_id.as_deref(), Some(key_a_id.as_str()));
            assert!(
                after.default_version > v0,
                "the default identity swap must be observable"
            );
        });
    }

    /// First registration out of pure-auto must bump too: a stale
    /// `{keyId: null, version: 0}` snapshot must not pass afterwards.
    #[test]
    fn custom_apply_first_registration_bumps_pure_auto() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (fpath, pubkey, _key) = write_plain_key_file(&dir, "k.bin");
            write_config_at_home(home.path(), &serde_json::json!({}));

            apply_confirmed_identity_key_path(
                &IdentityState::default(),
                &serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": fpath.display().to_string(), "pubkey": pubkey }),
            )
            .expect("first registration must apply");
            let after = identity_registry::read_store(&read_config_from_home(home.path())).unwrap();
            assert_eq!(after.keys.len(), 1);
            assert!(
                after.default_version > 0,
                "pure-auto → registered must be version-observable"
            );
            let refused = identity_registry::validate_snapshot(
                &after,
                "AQEBAQEBAQEBAQEBAQEBAQ",
                "d1",
                None,
                0,
            );
            assert_eq!(
                refused.unwrap_err(),
                "identity_binding_changed",
                "the stale pure-auto snapshot must no longer validate"
            );
        });
    }

    /// A drifted legacy FILE must not wedge recovery: migration leaves it
    /// unmigrated and the approved registration of a NEW file succeeds
    /// (codex round 3, finding 6).
    #[test]
    fn custom_apply_recovers_over_drifted_legacy_file() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (old_path, _pub_old, key_old) = write_plain_key_file(&dir, "old.bin");
            let (_p2, pub_new, key_new) = write_plain_key_file(&dir, "new.bin");
            // Drift: the pair names old_path but confirms the NEW key's material.
            write_config_at_home(
                home.path(),
                &serde_json::json!({
                    "identity_custom_key_path": old_path.display().to_string(),
                    "identity_custom_key_pubkey": key_new.public_key().to_openssh().unwrap(),
                }),
            );

            apply_confirmed_identity_key_path(
                &IdentityState::default(),
                &serde_json::json!({
                    "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                    "path": old_path.display().to_string(),
                    "pubkey": key_old.public_key().to_openssh().unwrap(),
                }),
            )
            .expect("re-confirming the live file must work over a drifted legacy pair");
            let on_disk = read_config_from_home(home.path());
            let store = identity_registry::read_store(&on_disk).unwrap();
            assert_eq!(store.keys.len(), 1);
            assert_eq!(
                store.keys[0].key_id,
                identity_registry::key_id_from_pubkey(key_old.public_key()).unwrap()
            );
            assert_eq!(
                on_disk["identity_custom_key_pubkey"],
                key_old.public_key().to_openssh().unwrap()
            );
            // pub_new is unused beyond scenario setup.
            let _ = pub_new;
        });
    }

    /// A broken legacy FILE must block NORMAL identity use with the file
    /// error (never fall through to auto-detect) while the explicit
    /// recovery apply still works over it (codex round 4, findings 1/6).
    #[test]
    fn legacy_unavailable_blocks_normal_use_but_not_recovery() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (_p, pub_new, key_new) = write_plain_key_file(&dir, "new.bin");
            write_config_at_home(
                home.path(),
                &serde_json::json!({
                    "identity_custom_key_path": "/definitely/missing/key",
                    "identity_custom_key_pubkey": "ssh-ed25519 AAAA",
                }),
            );

            // NORMAL read: the file error, never an auto-detect fallback.
            let _guard = crate::omta_config_write_lock();
            let err = store_snapshot_assuming_lock().unwrap_err();
            drop(_guard);
            assert!(err.starts_with("key_file_unavailable"), "unexpected: {err}");

            // RECOVERY apply: registering a good new file succeeds.
            let new_id = identity_registry::key_id_from_pubkey(key_new.public_key()).unwrap();
            apply_confirmed_identity_key_path(
                &IdentityState::default(),
                &serde_json::json!({
                    "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                    "path": dir.join("new.bin").display().to_string(),
                    "pubkey": pub_new,
                }),
            )
            .expect("recovery registration must work over a broken legacy pair");
            let store = identity_registry::read_store(&read_config_from_home(home.path())).unwrap();
            assert_eq!(store.keys.len(), 1);
            assert_eq!(store.keys[0].key_id, new_id);
        });
    }

    /// Replacing the file of an IMPLICIT single-key default (no explicit
    /// default field) must be version-observable too (codex round 4,
    /// finding 2).
    #[test]
    fn implicit_default_replace_is_version_observable() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let dir = home.path().join("keys");
            std::fs::create_dir_all(&dir).unwrap();
            let (fpath, _pub_a, key_a) = write_plain_key_file(&dir, "k.bin");
            let (_p2, _pub_b_unused, key_b) = write_plain_key_file(&dir, "b.bin");
            let pub_b = key_b.public_key().to_openssh().unwrap();

            // ONE entry, default_key_id = None (the implicit lone-entry state).
            let mut store = RegistryStore::default();
            register_entry(
                &mut store,
                IdentityKeyEntry {
                    key_id: identity_registry::key_id_from_pubkey(key_a.public_key()).unwrap(),
                    path: Some(fpath.display().to_string()),
                    pubkey_ssh: key_a.public_key().to_openssh().unwrap(),
                    comment: "t".into(),
                    created_at: 1,
                },
            )
            .unwrap();
            let key_a_id = store.keys[0].key_id.clone();
            write_config_at_home(home.path(), &serde_json::json!({}));
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }
            let v0 = store.default_version;

            let pem_b = key_b.to_openssh(ssh_key::LineEnding::LF).unwrap();
            std::fs::write(&fpath, pem_b.as_bytes()).unwrap();
            apply_confirmed_identity_key_path(
                &IdentityState::default(),
                &serde_json::json!({ "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID, "path": fpath.display().to_string(), "pubkey": pub_b }),
            )
            .expect("approved replace must apply");
            let after = identity_registry::read_store(&read_config_from_home(home.path())).unwrap();
            assert_ne!(after.default_key_id.as_deref(), Some(key_a_id.as_str()));
            assert!(
                after.default_version > v0,
                "the implicit-default identity swap must be observable"
            );
        });
    }

    /// A null-default (re-root) approval pins the LONE entry it displayed:
    /// a payload whose expectedLone no longer matches the store must fail
    /// instead of re-rooting a different identity (codex round 4, finding
    /// 2).
    #[test]
    fn real_apply_null_default_pins_the_lone_entry() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let mut store = RegistryStore::default();
            register_entry(&mut store, key_entry("kA", "/kA")).unwrap();
            write_config_at_home(home.path(), &serde_json::json!({}));
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }
            let a_id = kid("kA");

            // Mismatched expectedLone (claims a different lone entry) refuses.
            let wrong = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "default",
                "target": { "keyId": serde_json::Value::Null, "pubkey": serde_json::Value::Null },
                "oldDefault": serde_json::Value::Null,
                "oldDefaultVersion": store.default_version,
                "expectedLone": { "keyId": "ghost", "pubkey": "ssh-ed25519 AAAA" },
            });
            assert_eq!(
                apply_confirmed_binding_change(&wrong).unwrap_err(),
                "identity_binding_changed since confirmation; retry"
            );

            // The honest re-root approval applies.
            let honest = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "default",
                "target": { "keyId": serde_json::Value::Null, "pubkey": serde_json::Value::Null },
                "oldDefault": serde_json::Value::Null,
                "oldDefaultVersion": store.default_version,
                "expectedLone": {
                    "keyId": a_id,
                    "pubkey": store.keys.iter().find(|k| k.key_id == a_id).unwrap().pubkey_ssh,
                },
            });
            apply_confirmed_binding_change(&honest).expect("honest re-root must apply");
        });
    }

    /// Legacy fields of the WRONG JSON type are config corruption — never
    /// "absent" (which would classify the install as pure-auto and fall
    /// through to the auto key) (codex round 5, finding 2).
    #[test]
    fn corrupt_legacy_field_types_are_config_corruption() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            write_config_at_home(
                home.path(),
                &serde_json::json!({
                    "identity_custom_key_path": 123,
                    "identity_custom_key_pubkey": false,
                }),
            );
            let _guard = crate::omta_config_write_lock();
            let err = store_snapshot_assuming_lock().unwrap_err();
            drop(_guard);
            assert!(
                err.starts_with("identity config corrupt"),
                "unexpected: {err}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn registry_view_does_not_wait_for_a_replaced_key_file() {
        let home = tempfile::TempDir::new().unwrap();
        let fifo = home.path().join("key");
        let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let mut store = RegistryStore::default();
        register_entry(&mut store, key_entry("kA", fifo.to_str().unwrap())).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let view = build_registry_view_for(
                &store,
                &IdentityState::default(),
                crate::omtn_profiles::DEFAULT_PROFILE_ID,
            );
            assert_eq!(view.keys.len(), 1);
            assert!(!view.keys[0].encrypted);
            assert!(!serde_json::to_string(&view)
                .unwrap()
                .contains(fifo.to_str().unwrap()));
            assert!(!identity_key_info_at(&fifo).available);
            assert!(pubkey_of_private_file(&fifo).is_none());
            assert!(load_private_key(&fifo, None)
                .unwrap_err()
                .contains("not a regular file"));
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(3))
            .expect("key inspection and loading must not wait for a FIFO writer");
    }

    #[test]
    fn registry_view_scopes_unlock_state_and_omits_private_paths() {
        let mut store = RegistryStore::default();
        let home = tempfile::TempDir::new().unwrap();
        let path = home.path().join("identity.key");
        let key = key_entry("kA", path.to_str().unwrap());
        register_entry(&mut store, key.clone()).unwrap();
        let state = IdentityState::default();
        state.slots.lock().unwrap().insert(
            slot_key("profile-a", &key.key_id),
            KeySlot {
                signing_key: Some(IdentitySigningKey::Ed25519(SigningKey::from_bytes(&[7; 32]))),
                ..KeySlot::default()
            },
        );
        let view = build_registry_view_for(&store, &state, "profile-a");
        assert!(view.keys[0].unlocked);
        assert_eq!(view.keys[0].source, "explicit");
        let encoded = serde_json::to_value(view).unwrap();
        assert!(encoded["keys"][0].get("path").is_none());
        assert_eq!(encoded["keys"][0]["keyId"], key.key_id);
        for profile_id in ["profile-b", crate::omtn_profiles::DEFAULT_PROFILE_ID] {
            let other = build_registry_view_for(&store, &state, profile_id);
            assert!(!other.keys[0].unlocked);
        }
    }

    /// Retained per-device counters must reach omta (round 2 finding 2):
    /// after a clear, the view still exposes the device's version so a
    /// follower snapshot can be reconstructed.
    #[test]
    fn registry_view_exposes_device_versions_across_clear() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let mut store = RegistryStore::default();
            register_entry(&mut store, key_entry("kA", "/kA")).unwrap();
            register_entry(&mut store, key_entry("kB", "/kB")).unwrap();
            identity_registry::set_default_key(&mut store, &kid("kA")).unwrap();
            write_config_at_home(home.path(), &serde_json::json!({}));
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &store);
                crate::write_config(&cfg).unwrap();
            }
            let scope = "AQEBAQEBAQEBAQEBAQEBAQ";
            let state = IdentityState::default();

            let view0 = build_registry_view_for(
                &store,
                &state,
                crate::omtn_profiles::DEFAULT_PROFILE_ID,
            );
            assert!(
                view0.device_versions.get(scope).is_none(),
                "nothing retained before any binding"
            );

            let mut bound = store.clone();
            identity_registry::set_binding(&mut bound, scope, "dev-1", &kid("kB")).unwrap();
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &bound);
                crate::write_config(&cfg).unwrap();
            }
            let view1 = build_registry_view_for(
                &bound,
                &state,
                crate::omtn_profiles::DEFAULT_PROFILE_ID,
            );
            assert_eq!(
                view1.device_versions[scope]["dev-1"].as_u64(),
                view1.bindings[scope]["dev-1"]["bindingVersion"].as_u64(),
                "a live binding's counter matches its binding version"
            );

            identity_registry::clear_binding(&mut bound, scope, "dev-1").unwrap();
            {
                let mut cfg = identity_registry::read_config_strict().unwrap().unwrap();
                identity_registry::write_store_to_config(&mut cfg, &bound);
                crate::write_config(&cfg).unwrap();
            }
            let view2 = build_registry_view_for(
                &bound,
                &state,
                crate::omtn_profiles::DEFAULT_PROFILE_ID,
            );
            let retained = view2.device_versions[scope]["dev-1"].as_u64().unwrap();
            let (_, follow_version) = identity_registry::effective_binding(&bound, scope, "dev-1");
            assert_eq!(
                retained, follow_version,
                "cleared device still reconstructable from the view"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn real_apply_default_switch_and_legacy_mirror() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let mut store = RegistryStore::default();
            register_entry(&mut store, key_entry("kA", "/kA")).unwrap();
            register_entry(&mut store, key_entry("kB", "/kB")).unwrap();
            identity_registry::set_default_key(&mut store, &kid("kA")).unwrap();
            let mut cfg = serde_json::json!({});
            identity_registry::write_store_to_config(&mut cfg, &store);
            write_config_at_home(home.path(), &cfg);

            let payload = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "default",
                "target": { "keyId": kid("kB"), "pubkey": store.keys.iter().find(|k| k.key_id == kid("kB")).unwrap().pubkey_ssh },
                "oldDefault": kid("kA"),
                "oldDefaultVersion": store.default_version,
            });
            apply_confirmed_binding_change(&payload).unwrap();
            let on_disk = read_config_from_home(home.path());
            let after = identity_registry::read_store(&on_disk).unwrap();
            assert_eq!(after.default_key_id.as_deref(), Some(kid("kB").as_str()));
            assert!(after.default_version > store.default_version);
            // The legacy pair mirrors the new default (native downgrade +
            // legacy settings page stay coherent).
            assert_eq!(on_disk["identity_custom_key_path"], "/kB");
            assert_eq!(
                after
                    .keys
                    .iter()
                    .find(|k| k.key_id == kid("kB"))
                    .unwrap()
                    .pubkey_ssh,
                on_disk["identity_custom_key_pubkey"].as_str().unwrap()
            );

            // Stale default approval (default moved) refuses.
            let stale = serde_json::json!({
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "op": "default",
                "target": { "keyId": kid("kA"), "pubkey": store.keys.iter().find(|k| k.key_id == kid("kA")).unwrap().pubkey_ssh },
                "oldDefault": kid("kA"),
                "oldDefaultVersion": store.default_version,
            });
            assert_eq!(
                apply_confirmed_binding_change(&stale).unwrap_err(),
                "identity_binding_changed since confirmation; retry"
            );
        });
    }
}

/// issue #16 W5-02 / W5-03: the "is this key the global identity" lookup and
/// the capped key file read it shares with the custom-key probe.
#[cfg(test)]
mod own_pubkey_tests {
    use super::test_keys::{pubkey_line, write_plain_key};
    use super::*;
    use crate::identity_registry::register_entry;

    fn material(line: &str) -> ssh_key::PublicKey {
        parse_pubkey_material(line).expect("a parseable test key")
    }

    #[test]
    fn own_pubkey_comparison_is_key_material_only() {
        let mine = material(&pubkey_line(1));
        let other = material(&pubkey_line(2));
        assert!(is_own_pubkey(&mine, &mine));
        // Same key, different comment (omta appends the client name) — same.
        let commented = material(&format!("{} robin@laptop", pubkey_line(1)));
        assert!(is_own_pubkey(&commented, &mine));
        assert!(!is_own_pubkey(&other, &mine));
    }

    #[test]
    fn unparsable_candidate_is_never_own() {
        // Returns before touching any store or file: garbage is "not ours".
        assert!(!is_own_identity_pubkey(&IdentityState::default(), "not a key"));
        assert!(!is_own_identity_pubkey(&IdentityState::default(), ""));
        assert!(parse_pubkey_material("ssh-ed25519").is_none());
    }

    /// An encrypted OpenSSH key on disk plus its registry entry — known to
    /// the app but NOT loaded (locked) until a passphrase arrives.
    pub(super) fn registered_key(home: &std::path::Path, name: &str) -> IdentityKeyEntry {
        use rand_core::OsRng;
        use ssh_key::private::Ed25519Keypair;
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        let plain = PrivateKey::new(
            KeypairData::Ed25519(Ed25519Keypair::random(&mut OsRng)),
            name,
        )
        .unwrap();
        let pubkey_ssh = plain.public_key().to_openssh().unwrap();
        let key_id = identity_registry::key_id_from_pubkey(plain.public_key()).unwrap();
        let encrypted = plain.encrypt(&mut OsRng, "pass").unwrap();
        std::fs::write(
            ssh.join(name),
            encrypted.to_openssh(LineEnding::LF).unwrap().as_bytes(),
        )
        .unwrap();
        IdentityKeyEntry {
            key_id,
            path: Some(ssh.join(name).display().to_string()),
            pubkey_ssh,
            comment: name.to_string(),
            created_at: 1,
        }
    }

    pub(super) fn persist_store(store: &RegistryStore) {
        let mut cfg = serde_json::json!({});
        identity_registry::write_store_to_config(&mut cfg, store);
        crate::write_config(&cfg).unwrap();
    }

    fn pubkey_line_of(path: &std::path::Path) -> String {
        let pem = read_key_file_capped(path).unwrap();
        PrivateKey::from_openssh(&pem)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap()
    }

    /// issue #16 codex round 1: only the GLOBAL identity is "own". The wizard
    /// asks for `keyRef: {global: true}`, so with A as the default and B also
    /// registered, a plan that carries B must still get the foreign-key
    /// wording — even though B's private half lives here and B may be loaded
    /// for a device binding.
    #[test]
    fn default_registered_key_is_own_another_registered_key_is_not() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let a = registered_key(home.path(), "a");
            let b = registered_key(home.path(), "b");
            let mut store = RegistryStore::default();
            register_entry(&mut store, a.clone()).unwrap();
            register_entry(&mut store, b.clone()).unwrap();
            identity_registry::set_default_key(&mut store, &a.key_id).unwrap();
            persist_store(&store);

            // Nothing is loaded: both keys are locked (passphrase-protected).
            let state = IdentityState::default();
            assert!(state.slots.lock().unwrap().is_empty());
            assert!(
                is_own_identity_pubkey(&state, &a.pubkey_ssh),
                "the default key is the key the wizard was handed"
            );
            assert!(
                is_own_identity_pubkey(&state, &format!("{} client-name", a.pubkey_ssh)),
                "the client-name comment does not matter"
            );
            assert!(
                !is_own_identity_pubkey(&state, &b.pubkey_ssh),
                "a registered NON-default key gets the warning"
            );
            assert!(!is_own_identity_pubkey(&state, &pubkey_line(9)));

            // A loaded slot for B (say a device binding unlocked it) does not
            // turn B into the global identity.
            let b_path = PathBuf::from(b.path.clone().unwrap());
            state.slots.lock().unwrap().insert(
                b.key_id.clone(),
                KeySlot {
                    signing_key: Some(IdentitySigningKey::Ed25519(SigningKey::from_bytes(
                        &[7u8; 32],
                    ))),
                    path: Some(b_path),
                    pubkey_ssh: b.pubkey_ssh.clone(),
                    unlocked_at: None,
                    last_user_unlock_at: None,
                },
            );
            assert!(!is_own_identity_pubkey(&state, &b.pubkey_ssh));
            assert!(is_own_identity_pubkey(&state, &a.pubkey_ssh));

            // Moving the default to B flips both answers.
            let mut store = current_store().unwrap();
            identity_registry::set_default_key(&mut store, &b.key_id).unwrap();
            persist_store(&store);
            assert!(is_own_identity_pubkey(&state, &b.pubkey_ssh));
            assert!(!is_own_identity_pubkey(&state, &a.pubkey_ssh));
        });
    }

    /// issue #16 codex round 2: a registered entry WITHOUT a path is the
    /// "auto-detect" marker — the user confirmed the public key it records.
    /// When the candidate file has since changed to another key the load
    /// path refuses it (`identity_key_changed`), so the confirmation must
    /// not vouch for the new file either: B is a foreign key, A stays "own".
    #[test]
    fn auto_marker_entry_vouches_only_for_its_registered_key() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let a_line = pubkey_line(1);
            let a = IdentityKeyEntry {
                key_id: identity_registry::key_id_from_pubkey(&material(&a_line)).unwrap(),
                path: None,
                pubkey_ssh: a_line.clone(),
                comment: "auto".to_string(),
                created_at: 1,
            };
            let mut store = RegistryStore::default();
            register_entry(&mut store, a.clone()).unwrap();
            persist_store(&store);

            // … while the candidate file on disk now holds another key, B.
            let b_path = write_plain_key(home.path(), "id_ed25519_omt");
            let b_line = pubkey_line_of(&b_path);
            let state = IdentityState::default();
            assert!(
                !is_own_identity_pubkey(&state, &b_line),
                "the file's new key is not what the user confirmed"
            );
            assert!(is_own_identity_pubkey(&state, &a_line));
            // Even with B loaded (say another flow unlocked the file).
            state.slots.lock().unwrap().insert(
                identity_registry::key_id_from_pubkey(&material(&b_line)).unwrap(),
                KeySlot {
                    signing_key: Some(IdentitySigningKey::Ed25519(SigningKey::from_bytes(
                        &[7u8; 32],
                    ))),
                    path: Some(b_path),
                    pubkey_ssh: b_line.clone(),
                    unlocked_at: None,
                    last_user_unlock_at: None,
                },
            );
            assert!(!is_own_identity_pubkey(&state, &b_line));
            assert!(is_own_identity_pubkey(&state, &a_line));
            // With no marker entry at all the file's key is the auto identity.
            persist_store(&RegistryStore::default());
            assert!(is_own_identity_pubkey(&state, &b_line));
            assert!(!is_own_identity_pubkey(&state, &a_line));
        });
    }

    /// Pure-auto world: the global identity is the first EXISTING candidate
    /// in the auto-detection order. The second candidate (`~/.ssh/id_ed25519`,
    /// often the user's general-purpose key) only counts while it is the one
    /// that order picks (codex round 1: both candidates used to match).
    #[test]
    fn auto_identity_is_the_first_existing_candidate_only() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let state = IdentityState::default();
            assert!(!is_own_identity_pubkey(&state, &pubkey_line(3)));
            let personal = write_plain_key(home.path(), "id_ed25519");
            let personal_line = pubkey_line_of(&personal);
            // Only the personal key exists → auto-detection picks it → own.
            assert!(is_own_identity_pubkey(&state, &personal_line));
            // The app-specific key appears and outranks it.
            let app_key = write_plain_key(home.path(), "id_ed25519_omt");
            let app_line = pubkey_line_of(&app_key);
            assert!(is_own_identity_pubkey(&state, &format!("{app_line} client")));
            assert!(
                !is_own_identity_pubkey(&state, &personal_line),
                "the lower-priority candidate is no longer the global identity"
            );
        });
    }

    #[test]
    fn key_file_read_is_capped_and_regular_files_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("k");
        std::fs::write(&path, "ssh-ed25519 AAAA").unwrap();
        assert_eq!(read_key_file_capped(&path).unwrap(), "ssh-ed25519 AAAA");
        // Exactly at the cap is fine; one byte more is refused.
        let at_cap = dir.path().join("cap");
        std::fs::write(&at_cap, vec![b'a'; KEY_FILE_MAX_BYTES as usize]).unwrap();
        assert!(read_key_file_capped(&at_cap).is_ok());
        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'a'; KEY_FILE_MAX_BYTES as usize + 1]).unwrap();
        assert!(read_key_file_capped(&big)
            .unwrap_err()
            .contains("too large"));
        // Binary content is an invalid key file, not an unreadable one.
        let binary = dir.path().join("bin");
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_key_file_capped(&binary)
            .unwrap_err()
            .contains("not valid UTF-8"));
        // Directories and missing files are unavailable.
        assert!(read_key_file_capped(dir.path()).is_err());
        assert!(read_key_file_capped(&dir.path().join("nope")).is_err());

        // issue #16 codex round 1: the cap is enforced by the READ, never by
        // a size sampled beforehand — a source that yields more than any
        // prior sample suggested is still cut off at cap + 1 bytes.
        assert!(read_capped(std::io::repeat(b'a'), 16)
            .unwrap_err()
            .contains("too large"));
        let exact = std::io::Cursor::new(vec![b'a'; 16]);
        assert_eq!(read_capped(exact, 16).unwrap(), "a".repeat(16));
        assert_eq!(
            read_capped(std::io::Cursor::new(b"key".to_vec()), 16).unwrap(),
            "key"
        );

        #[cfg(unix)]
        {
            // Devices and FIFOs are not regular files. Both are now OPENED
            // (the type check runs on the handle), so a FIFO must be opened
            // non-blocking or this call would park forever waiting for a
            // writer — hence the worker thread with a deadline: a blocking
            // open fails the test instead of hanging it.
            let fifo = dir.path().join("fifo");
            let ok = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success();
            assert!(ok, "mkfifo failed");
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(read_key_file_capped(&fifo));
            });
            let err = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("opening the FIFO must not block")
                .unwrap_err();
            assert!(err.contains("not a regular file"), "unexpected: {err}");
            assert!(read_key_file_capped(std::path::Path::new("/dev/zero"))
                .unwrap_err()
                .contains("not a regular file"));
        }
    }
}

/// issue #16 W5-03: only a natively picked path reaches the pre-confirm key
/// probe, and that probe's read is capped and regular-files-only.
#[cfg(test)]
mod custom_key_pick_tests {
    use super::*;

    #[test]
    fn picked_path_authorizes_exactly_one_set_of_the_same_path() {
        let state = IdentityState::default();
        let key = "/home/u/.ssh/k";
        // No pick → nothing may be read.
        assert!(state.take_picked_key_path(1, key).is_none());
        state.note_picked_key_path(1, PathBuf::from(key));
        assert!(state.take_picked_key_path(2, key).is_none());
        // A different path is refused and does not spend the user's pick…
        assert!(state.take_picked_key_path(1, "/etc/ssh/ssh_host_ed25519_key").is_none());
        assert!(state.picked_key_path.lock().unwrap().is_some());
        // …the picked path is accepted once, and what comes back is the
        // picker's own value.
        assert_eq!(state.take_picked_key_path(1, key).as_deref(), Some(std::path::Path::new(key)));
        assert!(state.take_picked_key_path(1, key).is_none());
        assert!(state.picked_key_path.lock().unwrap().is_none());
        // A newer pick replaces the older one.
        state.note_picked_key_path(1, PathBuf::from("/a"));
        state.note_picked_key_path(1, PathBuf::from("/b"));
        assert!(state.take_picked_key_path(1, "/a").is_none());
        assert!(state.take_picked_key_path(1, "/b").is_some());
    }

    /// codex round 2: the page echoes the picked path back verbatim, and
    /// that exact string is what gets opened — no trimming (a trailing
    /// space is a legal POSIX file-name character), no re-encoding.
    #[cfg(unix)]
    #[test]
    fn the_path_that_is_authorized_is_the_path_that_opens() {
        use ssh_key::private::Ed25519Keypair;
        let dir = tempfile::TempDir::new().unwrap();
        let plain = dir.path().join("key ");
        let trimmed = dir.path().join("key");
        let write = |path: &PathBuf, seed: u8| {
            let mut secret = [0u8; 32];
            secret[0] = seed;
            let key = PrivateKey::new(
                KeypairData::Ed25519(Ed25519Keypair::from_seed(&secret)),
                "omt-issue16-test",
            )
            .unwrap();
            std::fs::write(path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
            key.public_key().to_openssh().unwrap()
        };
        let plain_line = write(&plain, 1);
        let trimmed_line = write(&trimmed, 2);
        assert_ne!(plain_line, trimmed_line);

        let state = IdentityState::default();
        state.note_picked_key_path(1, plain.clone());
        // The page handing back a "cleaned" path names ANOTHER file: refused,
        // and the user's pick is still pending.
        let err = claim_picked_key_path(&state, 1, trimmed.to_str().unwrap()).unwrap_err();
        assert!(err.starts_with("key_file_unpicked"), "unexpected: {err}");
        // A page-built look-alike of the picked path — `Path` comparison
        // calls these equal — is refused too (codex round 3): the trailing
        // slash would make the open fail, or resolve elsewhere.
        let slashed = format!("{}/", plain.to_str().unwrap());
        let err = claim_picked_key_path(&state, 1, &slashed).unwrap_err();
        assert!(err.starts_with("key_file_unpicked"), "unexpected: {err}");
        assert!(state.picked_key_path.lock().unwrap().is_some(), "the pick is still pending");
        // The path as picked opens exactly the file the user chose.
        let claimed = claim_picked_key_path(&state, 1, plain.to_str().unwrap()).unwrap();
        assert_eq!(claimed, plain);
        let (pubkey, _) = probe_custom_key_file(&claimed).unwrap();
        assert_eq!(pubkey, plain_line);
        assert_ne!(pubkey, trimmed_line);
        // Spent.
        assert!(claim_picked_key_path(&state, 1, plain.to_str().unwrap()).is_err());

        // … and the approval's round trip keeps that path: what is persisted
        // reads back as the same string, and the status probes THAT file.
        let mut cfg = serde_json::json!({});
        write_identity_key_entry_to_config(
            &mut cfg,
            &serde_json::json!({ "path": plain.to_str().unwrap(), "pubkey": plain_line }),
        )
        .unwrap();
        let entry = crate::custom_identity_key_entry_from_value(&cfg).expect("registered");
        assert_eq!(entry, (plain.to_str().unwrap().to_string(), plain_line.clone()));
        assert_eq!(
            cfg["identity_keys"][0]["path"],
            serde_json::json!(plain.to_str().unwrap()),
            "the registry entry keeps the path as confirmed"
        );
        let status = custom_key_status_for(Some(entry));
        assert_eq!(status.path.as_deref(), Some(plain.to_str().unwrap()));
        assert!(status.live, "the just-approved key must read as live: {:?}", status.problem);
        assert_eq!(status.problem, None);
        // The trimmed reader (the round-3 bug) would have reported the other
        // file — here: a different key.
        let trimmed_entry = crate::custom_identity_key_entry_from_value(&serde_json::json!({
            "identity_custom_key_path": trimmed.to_str().unwrap(),
            "identity_custom_key_pubkey": plain_line,
        }))
        .unwrap();
        assert_eq!(
            custom_key_status_for(Some(trimmed_entry)).problem.as_deref(),
            Some("identity_key_changed")
        );
    }

    #[test]
    fn stale_pick_does_not_authorize() {
        let state = IdentityState::default();
        *state.picked_key_path.lock().unwrap() = Some((
            1,
            PathBuf::from("/home/u/.ssh/k"),
            std::time::Instant::now() - PICKED_KEY_PATH_TTL,
        ));
        assert!(state.take_picked_key_path(1, "/home/u/.ssh/k").is_none());
    }

    #[test]
    fn custom_key_probe_reads_real_keys_only() {
        use rand_core::OsRng;
        use ssh_key::private::Ed25519Keypair;
        let dir = tempfile::TempDir::new().unwrap();
        // An encrypted key still probes (and reports `encrypted`): its
        // public half is cleartext — the confirm shows it before any prompt.
        let key = PrivateKey::new(
            KeypairData::Ed25519(Ed25519Keypair::random(&mut OsRng)),
            "omt-issue16-test",
        )
        .unwrap()
        .encrypt(&mut OsRng, "pass")
        .unwrap();
        let path = dir.path().join("k");
        std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let (pubkey, encrypted) = probe_custom_key_file(&path).expect("the key probes");
        assert!(encrypted);
        assert!(pubkey.starts_with("ssh-ed25519 "));

        let missing = probe_custom_key_file(&dir.path().join("nope")).unwrap_err();
        assert!(missing.starts_with("key_file_unavailable"), "unexpected: {missing}");

        // Oversized: refused by size, before a single byte is read.
        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'a'; KEY_FILE_MAX_BYTES as usize + 1]).unwrap();
        let err = probe_custom_key_file(&big).unwrap_err();
        assert!(err.contains("too large"), "unexpected: {err}");
        // Not a key at all.
        let junk = dir.path().join("junk");
        std::fs::write(&junk, b"not a key").unwrap();
        let err = probe_custom_key_file(&junk).unwrap_err();
        assert!(err.starts_with("key_file_invalid: failed to parse"), "unexpected: {err}");

        #[cfg(unix)]
        {
            // Device node / directory: refused by metadata alone — reading
            // /dev/zero to EOF never ends.
            let zero = probe_custom_key_file(std::path::Path::new("/dev/zero")).unwrap_err();
            assert!(zero.contains("not a regular file"), "unexpected: {zero}");
            let is_dir = probe_custom_key_file(dir.path()).unwrap_err();
            assert!(is_dir.contains("not a regular file"), "unexpected: {is_dir}");
        }
    }
}

/// issue #16 W5-04: the native wrong-passphrase throttle. The page's prompt
/// caps itself at 3 submissions, but injected JS can call `unlock_identity`
/// directly — the count lives next to the passphrase check.
#[cfg(test)]
mod unlock_throttle_tests {
    use super::*;
    use super::own_pubkey_tests::{persist_store, registered_key};
    use crate::identity_registry::register_entry;
    use std::time::{Duration, Instant};

    #[test]
    fn backoff_starts_after_the_free_attempts_and_doubles_to_a_cap() {
        for free in 0..=UNLOCK_FREE_ATTEMPTS {
            assert_eq!(unlock_backoff(free), Duration::ZERO);
        }
        assert_eq!(unlock_backoff(UNLOCK_FREE_ATTEMPTS + 1), Duration::from_secs(1));
        assert_eq!(unlock_backoff(UNLOCK_FREE_ATTEMPTS + 2), Duration::from_secs(2));
        assert_eq!(unlock_backoff(UNLOCK_FREE_ATTEMPTS + 3), Duration::from_secs(4));
        assert_eq!(unlock_backoff(UNLOCK_FREE_ATTEMPTS + 6), Duration::from_secs(32));
        // 64 s would be next; the cap wins, also for absurd counts.
        assert_eq!(unlock_backoff(UNLOCK_FREE_ATTEMPTS + 7), UNLOCK_BACKOFF_MAX);
        assert_eq!(unlock_backoff(u32::MAX), UNLOCK_BACKOFF_MAX);
    }

    #[test]
    fn throttle_is_per_key_file_and_resets_on_success_or_a_quiet_period() {
        let state = IdentityState::default();
        let t0 = Instant::now();
        let a = std::path::Path::new("/keys/a");
        let b = std::path::Path::new("/keys/b");
        // Admission now reserves the key's single in-flight slot; each probe
        // here drops its permit at once, like a finished attempt would.
        let admitted = |path: &std::path::Path, at: Instant| {
            state.unlock_admitted(path, at).is_ok()
        };
        // Typos are free: admitted immediately even right after a failure.
        for _ in 0..UNLOCK_FREE_ATTEMPTS {
            assert!(admitted(a, t0));
            state.unlock_failed(a, t0);
            assert!(admitted(a, t0));
        }
        // The next wrong passphrase arms a one-second wait — for THAT file.
        state.unlock_failed(a, t0);
        assert_eq!(
            state.unlock_admitted(a, t0 + Duration::from_millis(999)).unwrap_err(),
            "passphrase_invalid"
        );
        assert!(admitted(a, t0 + Duration::from_secs(1)));
        assert!(admitted(b, t0));
        // …and the wait doubles.
        state.unlock_failed(a, t0 + Duration::from_secs(1));
        assert!(!admitted(a, t0 + Duration::from_millis(2999)));
        assert!(admitted(a, t0 + Duration::from_secs(3)));
        // A correct passphrase clears the record.
        state.unlock_succeeded(a);
        assert!(admitted(a, t0 + Duration::from_secs(3)));
        assert!(state.unlock_throttle.lock().unwrap().is_empty());
        // …and the count really started over: the whole free allowance is
        // available again before a wait is armed.
        let armed_at = t0 + Duration::from_secs(4);
        let mut last = armed_at;
        for i in 0..UNLOCK_FREE_ATTEMPTS {
            last = armed_at + Duration::from_secs(u64::from(i));
            state.unlock_failed(a, last);
            assert!(admitted(a, last));
        }
        last += Duration::from_secs(u64::from(UNLOCK_FREE_ATTEMPTS));
        state.unlock_failed(a, last);
        assert!(!admitted(a, last));
        // A quiet period starts the count over: the first failure long after
        // the last one carries no inherited backoff.
        let quiet = last + UNLOCK_THROTTLE_QUIET + Duration::from_secs(1);
        state.unlock_failed(a, quiet);
        assert!(admitted(a, quiet));
    }

    /// codex round 2: admission reserves the key's single in-flight slot
    /// under the same lock as the deadline check, so two calls entering at
    /// once cannot both reach the KDF. The quiet-period reset and the
    /// success reset both keep the marker while the attempt is still running.
    #[test]
    fn a_key_has_at_most_one_unlock_in_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let state = std::sync::Arc::new(IdentityState::default());
        let key = PathBuf::from("/keys/busy");
        let t0 = Instant::now();

        // While a permit is held nothing else is admitted for that key —
        // for the busy reason, not the backoff one — and another key is free.
        let held = state.unlock_admitted(&key, t0).expect("first attempt is admitted");
        assert_eq!(state.unlock_admitted(&key, t0).unwrap_err(), UNLOCK_BUSY);
        assert!(state.unlock_admitted(std::path::Path::new("/keys/other"), t0).is_ok());
        // A failure during the attempt arms the backoff AND keeps the slot …
        for _ in 0..=UNLOCK_FREE_ATTEMPTS {
            state.unlock_failed(&key, t0);
        }
        assert!(state.unlock_throttle.lock().unwrap()[&key].in_progress);
        // … until the attempt ends: the backoff remains, the slot is free.
        drop(held);
        {
            let throttles = state.unlock_throttle.lock().unwrap();
            assert!(!throttles[&key].in_progress);
            assert!(throttles[&key].blocked_until.is_some(), "the backoff outlives the attempt");
        }
        assert_eq!(state.unlock_admitted(&key, t0).unwrap_err(), "passphrase_invalid");
        // A success during an attempt clears the counters, not the slot …
        {
            let again = state.unlock_admitted(&key, t0 + UNLOCK_BACKOFF_MAX * 2).unwrap();
            state.unlock_succeeded(&key);
            assert!(state.unlock_throttle.lock().unwrap()[&key].in_progress);
            assert_eq!(state.unlock_admitted(&key, t0).unwrap_err(), UNLOCK_BUSY);
            drop(again);
        }
        // … and once that attempt ends nothing is left to remember.
        assert!(state.unlock_throttle.lock().unwrap().is_empty(), "a clean record is dropped");

        // A failure long after the last one starts the count over the same
        // way — the in-flight slot is not part of that reset.
        {
            let again = state.unlock_admitted(&key, t0).unwrap();
            for _ in 0..=UNLOCK_FREE_ATTEMPTS {
                state.unlock_failed(&key, t0);
            }
            state.unlock_failed(&key, t0 + UNLOCK_THROTTLE_QUIET * 2);
            assert_eq!(state.unlock_admitted(&key, t0).unwrap_err(), UNLOCK_BUSY);
            {
                let throttles = state.unlock_throttle.lock().unwrap();
                assert!(throttles[&key].in_progress);
                assert_eq!(throttles[&key].failures, 1, "the quiet period started the count over");
            }
            drop(again);
        }
        assert!(
            state
                .unlock_admitted(&key, t0 + UNLOCK_THROTTLE_QUIET * 2)
                .is_ok(),
            "free again once the attempt ended"
        );

        // Four threads entering at once: at most ONE holds a key's slot.
        let in_flight = std::sync::Arc::new(AtomicUsize::new(0));
        let max_in_flight = std::sync::Arc::new(AtomicUsize::new(0));
        let admitted_total = std::sync::Arc::new(AtomicUsize::new(0));
        // (a fresh key: the one above still carries a synthetic-future backoff)
        let key = std::sync::Arc::new(PathBuf::from("/keys/race"));
        let start = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let state = state.clone();
                let start = start.clone();
                let key = key.clone();
                let in_flight = in_flight.clone();
                let max_in_flight = max_in_flight.clone();
                let admitted_total = admitted_total.clone();
                std::thread::spawn(move || {
                    start.wait();
                    for _ in 0..300 {
                        if let Ok(_permit) = state.unlock_admitted(&key, Instant::now()) {
                            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                            max_in_flight.fetch_max(now, Ordering::SeqCst);
                            admitted_total.fetch_add(1, Ordering::SeqCst);
                            std::thread::yield_now();
                            in_flight.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(admitted_total.load(Ordering::SeqCst) > 0);
        assert_eq!(
            max_in_flight.load(Ordering::SeqCst),
            1,
            "two attempts held the same key's slot at once"
        );
        assert!(
            state.unlock_throttle.lock().unwrap().values().all(|t| !t.in_progress),
            "a slot leaked"
        );
    }

    /// End to end through the real unlock path: after the free attempts, a
    /// throttled call is refused BEFORE the key is decrypted — the CORRECT
    /// passphrase is rejected too, which is only possible if the KDF never
    /// ran — and once the wait is over the same passphrase unlocks.
    #[test]
    fn wrong_passphrases_throttle_the_key_before_the_kdf() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let entry = registered_key(home.path(), "locked");
            let mut store = RegistryStore::default();
            register_entry(&mut store, entry.clone()).unwrap();
            persist_store(&store);

            let state = IdentityState::default();
            let target = TargetKey::Registered(entry);
            let attempt = |pass: &str| {
                unlock_target(
                    &state,
                    pass.to_string(),
                    &target,
                    UnlockCall::BareKeyId,
                    None,
                    crate::config_write_generation(),
                )
            };
            // The free attempts: wrong is wrong, right would work.
            for _ in 0..UNLOCK_FREE_ATTEMPTS {
                assert_eq!(attempt("nope").unwrap_err(), "passphrase_invalid");
            }
            // One more wrong passphrase arms the throttle …
            assert_eq!(attempt("nope").unwrap_err(), "passphrase_invalid");
            // … so even the correct passphrase is refused right now.
            assert_eq!(attempt("pass").unwrap_err(), "passphrase_invalid");
            assert!(state.slots.lock().unwrap().is_empty(), "nothing was unlocked");

            // Once the wait is over the same passphrase unlocks.
            {
                let mut throttles = state.unlock_throttle.lock().unwrap();
                let file = home.path().join(".ssh").join("locked");
                throttles.get_mut(&file).unwrap().blocked_until = Some(Instant::now());
            }
            let unlocked = attempt("pass").expect("admitted after the wait");
            assert!(unlocked.starts_with("ssh-ed25519 "));
            assert!(state.unlock_throttle.lock().unwrap().is_empty(), "success clears the record");
        });
    }

    /// codex round 2: a second call for a key whose attempt is still
    /// decrypting is refused with its own code — before the KDF, so it is
    /// neither counted as a wrong passphrase nor told anything about the
    /// passphrase — and no return path leaves the key wedged in "busy".
    #[test]
    fn a_second_call_during_an_attempt_is_busy_not_invalid() {
        let home = tempfile::TempDir::new().unwrap();
        with_test_home(home.path(), || {
            let entry = registered_key(home.path(), "locked");
            let mut store = RegistryStore::default();
            register_entry(&mut store, entry.clone()).unwrap();
            persist_store(&store);
            let state = IdentityState::default();
            let target = TargetKey::Registered(entry);
            let attempt = |pass: &str| {
                unlock_target(
                    &state,
                    pass.to_string(),
                    &target,
                    UnlockCall::BareKeyId,
                    None,
                    crate::config_write_generation(),
                )
            };
            let file = home.path().join(".ssh").join("locked");
            let not_busy = || {
                state
                    .unlock_throttle
                    .lock()
                    .unwrap()
                    .values()
                    .all(|t| !t.in_progress)
            };
            // Hold the key's slot, as a still-running attempt would.
            let running = state.unlock_admitted(&file, Instant::now()).unwrap();
            let err = attempt("pass").unwrap_err();
            assert!(err.starts_with("unlock_busy"), "unexpected: {err}");
            assert!(state.slots.lock().unwrap().is_empty());
            drop(running);
            assert!(not_busy());
            // The slot freed, the very same call goes through …
            assert!(attempt("pass").expect("not busy any more").starts_with("ssh-ed25519 "));
            assert!(not_busy(), "the failure paths freed the slot too");
            // … and so does the path after a wrong passphrase.
            assert_eq!(attempt("nope").unwrap_err(), "passphrase_invalid");
            assert!(not_busy());
            assert!(attempt("pass").expect("freed after a failure").starts_with("ssh-ed25519 "));
        });
    }
}
