//! Multi-key identity registry, shared by the shells (gitea#5, B2-a hoisted
//! to `crates/` in B2-b step 1; mounted per crate via `#[path]` thin shells
//! — desktop injects its `desktop.json` config path, android/iOS point the
//! same core at their keystore store file).
//!
//! Contract: `release/docs/contracts/connection-keys-b2a.md` (frozen
//! 2026-09-15). This module owns the CONFIG layer — the persisted key
//! registry, the per-(scope,device) binding table and its version counters,
//! the keyId derivation and the legacy single-custom-key migration. The
//! runtime (which key is unlocked where) lives in each shell's identity
//! module; omta never sees a private path — it addresses keys by keyId only
//! (issue #128 boundary).
//!
//! Persisted shapes inside the store JSON (native-private, snake_case; the
//! IPC views exposed to omta are the camelCase contract spellings):
//!
//! ```text
//! identity_keys:             [{ key_id, path|null, pubkey_ssh, comment, created_at }]
//! identity_default_key_id:   key_id | null        // null = 唯一键隐式默认
//! identity_key_bindings:     { [scope]: { [deviceId]: { key_id, binding_version } } }
//! identity_default_version:  u64                  // native bookkeeping: bumps on
//!                                                 // EVERY default switch, so devices
//!                                                 // that FOLLOW the default (no
//!                                                 // explicit binding, in ANY scope —
//!                                                 // including scopes native has never
//!                                                 // seen) still observe the change
//! identity_binding_versions: { ["scope\u{0}device"]: u64 } // native bookkeeping:
//!                                                 // monotonic per-device counters that
//!                                                 // OUTLIVE entry removal, else a
//!                                                 // clear→re-follow or A→B→A sequence
//!                                                 // replays an old snapshot
//! ```
//!
//! # Version model (one rule, everywhere)
//!
//! The effective version of a (scope, device) is:
//!
//! - explicit binding present → its `binding_version` (which is the device
//!   counter at bind time; a default switch re-bumps every known device
//!   counter, so it never lags `default_version`);
//! - otherwise (following the default) → `max(default_version, device
//!   counter for that (scope, device) or 0)`.
//!
//! The device counter survives binding removal, so every transition —
//! follow→bind→clear→follow, A→B→A, default A→B→A in a scope native has
//! never seen — moves the effective version forward. Snapshots that pin only
//! a version (no keyId) are therefore still invalidated by any binding or
//! default change; keyId comparison is defence in depth, never the sole
//! guard.
//!
//! The last two keys are deliberately additive bookkeeping beyond the frozen
//! contract shape: `bindingVersion` lives inside each binding entry (the
//! frozen shape); the counters are the only state in this module that may
//! never move backwards.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// One registered identity key. `path: None` is the "自动检测" marker
/// (contract §3): the historical `~/.ssh` detection order picks the file at
/// load time and the registry entry never pins a concrete path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IdentityKeyEntry {
    pub key_id: String,
    /// `None` = auto-detected file (semantics preserved, not frozen to a
    /// path). `Some` = an explicit file native registered and confirmed.
    pub path: Option<String>,
    /// The public key the file held when the entry was written. Explicit
    /// entries re-verify against the live file before signing
    /// (`identity_key_changed`); auto entries only record it for display and
    /// keyId bookkeeping — the historical auto path had no confirmed-pubkey
    /// enforcement and B2-a does not silently add one (that would turn a
    /// legitimate local key rotation into a lockout with no recovery UI).
    pub pubkey_ssh: String,
    pub comment: String,
    /// Unix seconds (wall clock) — display/ordering only, never trusted for
    /// security decisions.
    pub created_at: u64,
}

/// The binding table plus the native version-counter bookkeeping, read
/// together.
#[derive(Debug, Clone, Default)]
pub struct RegistryStore {
    pub keys: Vec<IdentityKeyEntry>,
    pub default_key_id: Option<String>,
    pub bindings: serde_json::Map<String, serde_json::Value>,
    pub default_version: u64,
    pub binding_versions: serde_json::Map<String, serde_json::Value>,
}

// ─── keyId (contract §1.1) ────────────────────────────────────────────────────

/// `keyId = base64url_nopad(SHA256(SSH_wire_blob)[0..16])`.
///
/// The wire blob is the raw `string alg + string key` SSH public-key blob —
/// the same bytes that base64-decode out of an `authorized_keys` line, and
/// exactly what `ssh_key::public::KeyData::encode` writes. Comment, path and
/// display text never enter the hash. Index only, never a secret.
pub fn key_id_from_wire_blob(wire_blob: &[u8]) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(wire_blob);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&digest[..16])
}

/// [`key_id_from_wire_blob`] for a parsed OpenSSH public key.
pub fn is_terminal_identity_algorithm(algorithm: &ssh_key::Algorithm) -> bool {
    matches!(
        algorithm,
        ssh_key::Algorithm::Ed25519
            | ssh_key::Algorithm::Ecdsa {
                curve: ssh_key::EcdsaCurve::NistP384
            }
    )
}

pub fn key_id_from_pubkey(pubkey: &ssh_key::PublicKey) -> Result<String, String> {
    let mut wire = Vec::new();
    ssh_encoding::Encode::encode(pubkey.key_data(), &mut wire)
        .map_err(|e| format!("key_file_invalid: failed to encode public key: {e}"))?;
    Ok(key_id_from_wire_blob(&wire))
}

/// Full-key comparison (contract §1.1: 索引非身份). Same keyId with different
/// full keys is a truncation collision and must be REFUSED; the same key
/// rendered with different comments must stay equal.
pub fn same_public_key(a: &ssh_key::PublicKey, b: &ssh_key::PublicKey) -> bool {
    a.key_data() == b.key_data()
}

// ─── strict config reading ────────────────────────────────────────────────────

/// The store file read STRICTLY for identity purposes (contract §3: 配置损坏
/// → 报错并保持现状，绝不生成替代身份). A missing store file is "pure auto"
/// and fine; an UNPARSABLE file is corruption and must refuse rather than
/// degrade to "no identity". Path is INJECTED by the mounting shell (B2-b
/// step 1 hoist: desktop passes its config path, android passes the keystore
/// registry file) — the core never resolves a path itself.
pub fn read_config_strict_at(
    path: Option<&std::path::Path>,
) -> Result<Option<serde_json::Value>, String> {
    let Some(path) = path else {
        return Ok(None);
    };
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("identity config unreadable: {e}")),
    };
    let cfg: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("identity config corrupt: {e}"))?;
    if !cfg.is_object() {
        return Err("identity config corrupt: not a JSON object".to_string());
    }
    Ok(Some(cfg))
}

fn str_map_strict(
    value: &serde_json::Value,
    what: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    match value {
        serde_json::Value::Null => Ok(Default::default()),
        serde_json::Value::Object(map) => Ok(map.clone()),
        other => Err(format!("identity config corrupt: {what} is {other}")),
    }
}

/// Version counters must be actual numbers — a corrupt value silently read
/// as 0 would rewind the monotonic history (codex review round 2).
fn counters_strict(
    value: &serde_json::Value,
    what: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let map = str_map_strict(value, what)?;
    for (key, entry) in &map {
        if entry.as_u64().is_none() {
            return Err(format!(
                "identity config corrupt: {what}[{key}] is not a version number"
            ));
        }
    }
    Ok(map)
}

/// One binding entry: `{ key_id: string, binding_version: number }`. Nested
/// corruption must refuse, never resolve as "no binding" (that would let a
/// (None, 0) snapshot through to the auto key — codex review round 2).
fn validate_binding_entry(
    scope: &str,
    device: &str,
    entry: &serde_json::Value,
) -> Result<(), String> {
    let Some(obj) = entry.as_object() else {
        return Err(format!(
            "identity config corrupt: binding {scope}/{device} is not an object"
        ));
    };
    if obj.get("key_id").and_then(|v| v.as_str()).is_none()
        || obj
            .get("binding_version")
            .and_then(|v| v.as_u64())
            .is_none()
    {
        return Err(format!(
            "identity config corrupt: binding {scope}/{device} lacks key_id/binding_version"
        ));
    }
    Ok(())
}

// ─── accessors ────────────────────────────────────────────────────────────────

/// Strictly parse the registry entries. A present-but-malformed entry is
/// corruption, never silently skipped.
pub fn registry_entries_strict(cfg: &serde_json::Value) -> Result<Vec<IdentityKeyEntry>, String> {
    match cfg.get("identity_keys") {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(list)) => list
            .iter()
            .map(|v| {
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("identity config corrupt: bad identity_keys entry: {e}"))
            })
            .collect(),
        Some(other) => Err(format!("identity config corrupt: identity_keys is {other}")),
    }
}

pub fn default_key_id(cfg: &serde_json::Value) -> Option<String> {
    cfg["identity_default_key_id"].as_str().map(str::to_string)
}

/// Read every registry-related key as one consistent snapshot, strictly.
pub fn read_store(cfg: &serde_json::Value) -> Result<RegistryStore, String> {
    let bindings = str_map_strict(&cfg["identity_key_bindings"], "identity_key_bindings")?;
    for (scope, devices) in &bindings {
        let Some(devices) = devices.as_object() else {
            return Err(format!(
                "identity config corrupt: bindings[{scope}] is not an object"
            ));
        };
        for (device, entry) in devices {
            validate_binding_entry(scope, device, entry)?;
        }
    }
    let keys = registry_entries_strict(cfg)?;
    let mut seen = std::collections::HashSet::new();
    for key in &keys {
        if !seen.insert(key.key_id.as_str()) {
            return Err(format!(
                "identity config corrupt: duplicate registered keyId {}",
                key.key_id
            ));
        }
    }
    let default_version = match cfg.get("identity_default_version") {
        None | Some(serde_json::Value::Null) => 0,
        Some(v) => v
            .as_u64()
            .ok_or("identity config corrupt: identity_default_version is not a number")?,
    };
    match cfg.get("identity_default_key_id") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::String(_)) => {}
        Some(other) => {
            return Err(format!(
                "identity config corrupt: identity_default_key_id is {other}"
            ))
        }
    }
    Ok(RegistryStore {
        keys,
        default_key_id: default_key_id(cfg),
        bindings,
        default_version,
        binding_versions: counters_strict(
            &cfg["identity_binding_versions"],
            "identity_binding_versions",
        )?,
    })
}

pub fn write_store_to_config(cfg: &mut serde_json::Value, store: &RegistryStore) {
    let obj = cfg
        .as_object_mut()
        .expect("desktop config is always a JSON object");
    obj.insert(
        "identity_keys".to_string(),
        serde_json::to_value(&store.keys).expect("keys serialize"),
    );
    obj.insert(
        "identity_default_key_id".to_string(),
        store
            .default_key_id
            .clone()
            .map(serde_json::Value::String)
            .unwrap_or(serde_json::Value::Null),
    );
    obj.insert(
        "identity_key_bindings".to_string(),
        serde_json::Value::Object(store.bindings.clone()),
    );
    obj.insert(
        "identity_default_version".to_string(),
        serde_json::json!(store.default_version),
    );
    obj.insert(
        "identity_binding_versions".to_string(),
        serde_json::Value::Object(store.binding_versions.clone()),
    );
}

// ─── invariants & validation ──────────────────────────────────────────────────

/// `identity_default_key_id: null` is only meaningful as the single-key
/// implicit default (contract §1.2). More than one entry forces an explicit
/// default.
pub fn validate_invariants(store: &RegistryStore) -> Result<(), String> {
    if store.default_key_id.is_none() && store.keys.len() > 1 {
        return Err(
            "identity registry invariant violated: multiple keys with no default".to_string(),
        );
    }
    let ids: std::collections::HashSet<&str> =
        store.keys.iter().map(|k| k.key_id.as_str()).collect();
    if let Some(default) = &store.default_key_id {
        if !ids.contains(default.as_str()) {
            return Err(format!(
                "identity registry invariant violated: default key {default} is not registered"
            ));
        }
    }
    // Every binding must reference a REGISTERED key (a dangling binding can
    // never resolve, and would pin an unregistered identity), and every
    // registered keyId must be exactly the hash of its own public key
    // (codex review round 4, finding 7).
    for key in &store.keys {
        let derived =
            key_id_from_pubkey(&ssh_key::PublicKey::from_openssh(&key.pubkey_ssh).map_err(
                |e| format!("identity config corrupt: registered public key unparsable: {e}"),
            )?)?;
        if derived != key.key_id {
            return Err(format!(
                "identity registry invariant violated: keyId {} does not match its public key (derived {derived})",
                key.key_id
            ));
        }
    }
    // Every live binding needs its retained counter, and the counter can
    // never sit BELOW the binding's own version — otherwise a later default
    // bump would rewrite the binding version BACKWARDS (codex review round
    // 3, finding 7).
    for (scope, devices) in &store.bindings {
        let Some(devices) = devices.as_object() else {
            return Err("identity config corrupt: bindings scope is not an object".to_string());
        };
        for (device, entry) in devices {
            let bound_key = entry
                .get("key_id")
                .and_then(|v| v.as_str())
                .ok_or("identity config corrupt: binding entry lacks key_id")?;
            if !ids.contains(bound_key) {
                return Err(format!(
                    "identity registry invariant violated: binding {scope}/{device} references unregistered key {bound_key}"
                ));
            }
            let version = entry
                .get("binding_version")
                .and_then(|v| v.as_u64())
                .ok_or("identity config corrupt: binding entry lacks binding_version")?;
            let counter = store
                .binding_versions
                .get(&format!("{scope}\u{0}{device}"))
                .and_then(|v| v.as_u64())
                .ok_or_else(|| {
                    format!(
                        "identity registry invariant violated: binding {scope}/{device} has no retained counter"
                    )
                })?;
            if counter < version {
                return Err(format!(
                    "identity registry invariant violated: counter {counter} < binding version {version} for {scope}/{device}"
                ));
            }
        }
    }
    Ok(())
}

/// scope is opaque to native but has a frozen shape: 16 bytes, base64url
/// unpadded (22 chars) — omta derives it from the canonical omts URL plus the
/// account stable id. deviceId is a lookup-only label. Neither ever leaves
/// the binding table except back to the page that supplied them.
pub fn validate_scope(scope: &str) -> Result<(), String> {
    use base64::Engine;
    if scope.len() != 22 {
        return Err("invalid scope".to_string());
    }
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(scope)
        .map_err(|_| "invalid scope".to_string())?;
    if raw.len() != 16 {
        return Err("invalid scope".to_string());
    }
    Ok(())
}

pub fn validate_device_id(device_id: &str) -> Result<(), String> {
    if device_id.is_empty()
        || device_id.len() > 128
        || !device_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '@'))
    {
        return Err("invalid deviceId".to_string());
    }
    Ok(())
}

fn counter_get(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> u64 {
    // NOTE: serde_json::Map PANICS on `map[key]` for a missing key (unlike
    // Value indexing) — always go through .get().
    map.get(key).and_then(|v| v.as_u64()).unwrap_or(0)
}

fn counter_bump(map: &mut serde_json::Map<String, serde_json::Value>, key: &str) -> u64 {
    let next = counter_get(map, key) + 1;
    map.insert(key.to_string(), serde_json::json!(next));
    next
}

/// Internal composite key for the per-(scope,device) monotonic counter. The
/// NUL separator can never appear in either part (both are validated above),
/// so the mapping is injective.
fn binding_counter_key(scope: &str, device_id: &str) -> String {
    format!("{scope}\u{0}{device_id}")
}

/// The key a device FOLLOWS when it has no explicit binding: the explicit
/// default, or the lone entry of a single-key registry (implicit default,
/// contract §1.2). `None` only for a truly empty registry (pure-auto).
pub fn follower_key_id(store: &RegistryStore) -> Option<String> {
    if let Some(default) = &store.default_key_id {
        return Some(default.clone());
    }
    match store.keys.as_slice() {
        [single] => Some(single.key_id.clone()),
        _ => None,
    }
}

/// The effective version a (scope, device) snapshot must carry. One rule for
/// every state:
/// - explicit binding → its entry version (a default switch re-bumps known
///   device counters, so it never lags `default_version`);
/// - following the default → `max(default_version, device counter)`. The
///   counter survives removal, so follow→bind→clear→follow and A→B→A both
///   move forward; `default_version` covers scopes with no counter at all.
pub fn effective_version(store: &RegistryStore, scope: &str, device_id: &str) -> u64 {
    let counter = counter_get(
        &store.binding_versions,
        &binding_counter_key(scope, device_id),
    );
    if let Some(entry) = store
        .bindings
        .get(scope)
        .and_then(|devices| devices.get(device_id))
    {
        return entry["binding_version"].as_u64().unwrap_or(counter);
    }
    std::cmp::max(store.default_version, counter)
}

/// The (keyId, version) a snapshot comparison must match for
/// `scope`/`device`: the explicit binding when present, otherwise the key the
/// device follows (explicit default or implicit single entry) versioned by
/// [`effective_version`]. A truly empty registry resolves key `None` — the
/// pure-auto single key.
pub fn effective_binding(
    store: &RegistryStore,
    scope: &str,
    device_id: &str,
) -> (Option<String>, u64) {
    if let Some(entry) = store
        .bindings
        .get(scope)
        .and_then(|devices| devices.get(device_id))
    {
        let key_id = entry["key_id"].as_str().map(str::to_string);
        let version = entry["binding_version"].as_u64().unwrap_or(0);
        return (key_id, version);
    }
    (
        follower_key_id(store),
        effective_version(store, scope, device_id),
    )
}

/// Validate an omta operation snapshot (contract §1.2/§1.3): the page read
/// (keyId, bindingVersion) from the registry at some point; if either no
/// longer matches what native would use NOW, the operation is stale.
///
/// `snapshot_key_id: None` means "whatever is effective" (the caller only
/// pinned the version) — key equality is then not checked. Returns the
/// effective keyId; an empty string means the pure-auto key.
pub fn validate_snapshot(
    store: &RegistryStore,
    scope: &str,
    device_id: &str,
    snapshot_key_id: Option<&str>,
    snapshot_version: u64,
) -> Result<String, String> {
    let (effective_key_id, effective_version) = effective_binding(store, scope, device_id);
    if snapshot_version != effective_version {
        return Err("identity_binding_changed".to_string());
    }
    if let (Some(snapshot), Some(effective)) = (snapshot_key_id, effective_key_id.as_deref()) {
        if snapshot != effective {
            return Err("identity_binding_changed".to_string());
        }
    }
    // A page can only pin a keyId it read from the registry; pinning one
    // while native resolves "no key" (empty registry) means the registry
    // moved underneath the snapshot — never fall through to the auto key.
    if snapshot_key_id.is_some() && effective_key_id.is_none() {
        return Err("identity_key_not_found".to_string());
    }
    match effective_key_id {
        // The effective key must be registered — an unregistered keyId means
        // the registry moved underneath the snapshot.
        Some(key_id) => {
            if !store.keys.iter().any(|k| k.key_id == key_id) {
                return Err("identity_key_not_found".to_string());
            }
            Ok(key_id)
        }
        // Empty registry = pure-auto single-key mode; the auto-detected file
        // is the target.
        None => Ok(String::new()),
    }
}

// ─── mutations (all version-bumping) ─────────────────────────────────────────

/// The next monotonic version for a (scope, device): one above its own
/// counter AND one above the version the device currently observes — a
/// transition must be visible to version-only snapshots too (e.g. a first
/// bind while the follower version equals the fresh counter).
fn next_binding_version(store: &RegistryStore, scope: &str, device_id: &str) -> u64 {
    let counter = counter_get(
        &store.binding_versions,
        &binding_counter_key(scope, device_id),
    );
    std::cmp::max(counter, effective_version(store, scope, device_id)) + 1
}

/// Set or replace the binding for (scope, device). Returns the new binding
/// version. Refuses an unregistered keyId (`identity_key_not_found`).
pub fn set_binding(
    store: &mut RegistryStore,
    scope: &str,
    device_id: &str,
    key_id: &str,
) -> Result<u64, String> {
    validate_scope(scope)?;
    validate_device_id(device_id)?;
    if !store.keys.iter().any(|k| k.key_id == key_id) {
        return Err("identity_key_not_found".to_string());
    }
    let version = next_binding_version(store, scope, device_id);
    store.binding_versions.insert(
        binding_counter_key(scope, device_id),
        serde_json::json!(version),
    );
    store
        .bindings
        .entry(scope.to_string())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .expect("binding scope is an object")
        .insert(
            device_id.to_string(),
            serde_json::json!({ "key_id": key_id, "binding_version": version }),
        );
    Ok(version)
}

/// Remove the binding for (scope, device). The device returns to following
/// the default, but its monotonic counter moves ABOVE the version it currently
/// observes — the following state it re-enters is versioned beyond anything
/// it saw before, so a snapshot from the previous following period can never
/// validate again (nor can one from the removed binding).
pub fn clear_binding(
    store: &mut RegistryStore,
    scope: &str,
    device_id: &str,
) -> Result<u64, String> {
    validate_scope(scope)?;
    validate_device_id(device_id)?;
    let version = next_binding_version(store, scope, device_id);
    store.binding_versions.insert(
        binding_counter_key(scope, device_id),
        serde_json::json!(version),
    );
    if let Some(devices) = store
        .bindings
        .get_mut(scope)
        .and_then(|v| v.as_object_mut())
    {
        devices.remove(device_id);
        if devices.is_empty() {
            store.bindings.remove(scope);
        }
    }
    Ok(version)
}

/// Switch the global default key (contract §4: 全局默认切换 is gated).
///
/// Invalidations: the global default version bumps — which re-versions every
/// following device in EVERY scope, including scopes native has never seen
/// (a follower snapshot always carries default_version) — and every known
/// device counter bumps with its binding entry, re-versioning explicitly
/// bound devices as well (contract §1.2: a default switch moves every
/// device's bindingVersion; over-invalidation is deliberate and cheap).
pub fn set_default_key(store: &mut RegistryStore, key_id: &str) -> Result<(), String> {
    if !store.keys.iter().any(|k| k.key_id == key_id) {
        return Err("identity_key_not_found".to_string());
    }
    store.default_key_id = Some(key_id.to_string());
    bump_default_version(store);
    Ok(())
}

/// Pin the implicit lone key as the explicit default WITHOUT re-versioning
/// the world — the registration fixup arm (generate/import adding a second
/// key forces an explicit default, contract §1.2 invariant). Safe because
/// None→Some(previous) moves no (scope, device) effective binding: the
/// follower key is the same key and neither `default_version` nor any
/// device counter changes, so snapshots taken before the registration stay
/// valid. A `set_default_key` bump here would stale every following page's
/// snapshot as `identity_binding_changed` even though nothing moved — the
/// fixup is not a switch, and a real switch keeps its bump.
pub fn set_default_key_no_bump(store: &mut RegistryStore, key_id: &str) -> Result<(), String> {
    if !store.keys.iter().any(|k| k.key_id == key_id) {
        return Err("identity_key_not_found".to_string());
    }
    store.default_key_id = Some(key_id.to_string());
    Ok(())
}

/// Bump the global default version and every known device counter + binding
/// entry. Kept separate so a null-default transition (the single-key
/// implicit state) can invalidate followers the same way.
pub fn bump_default_version(store: &mut RegistryStore) {
    store.default_version += 1;
    // Every device native has EVER seen: live bindings AND the counters that
    // survived a clear. A retained counter that outlives its binding would
    // otherwise freeze the follower version at the old value and replay an
    // old snapshot after default A→B→A (codex review round 2).
    let keys: Vec<String> = store.binding_versions.keys().cloned().collect();
    for counter_key in keys {
        let version = counter_bump(&mut store.binding_versions, &counter_key);
        if let Some((scope, device)) = counter_key.split_once('\u{0}') {
            if let Some(entry) = store
                .bindings
                .get_mut(scope)
                .and_then(|devices| devices.get_mut(device))
            {
                entry
                    .as_object_mut()
                    .expect("binding entry is an object")
                    .insert("binding_version".to_string(), serde_json::json!(version));
            }
        }
    }
    // Live bindings WITHOUT a counter yet cannot exist (set_binding always
    // writes one) — covered by the loop above.
}

/// Register a key entry. Refusal rules (contract §1.1):
/// - same keyId as an existing entry: idempotent no-op ONLY when the full
///   public key AND path match; a different full key with the same keyId is
///   a truncation collision → refuse (`identity_key_collision`); the same
///   key with a different path is an explicit re-point the confirm flow owns;
/// - same explicit path as an existing entry → refuse.
pub fn register_entry(store: &mut RegistryStore, entry: IdentityKeyEntry) -> Result<(), String> {
    let incoming = ssh_key::PublicKey::from_openssh(&entry.pubkey_ssh)
        .map_err(|e| format!("key_file_invalid: failed to parse incoming public key: {e}"))?;
    if let Some(existing) = store.keys.iter().find(|k| k.key_id == entry.key_id) {
        let existing_key = ssh_key::PublicKey::from_openssh(&existing.pubkey_ssh).map_err(|e| {
            format!("identity config corrupt: registered public key unparsable: {e}")
        })?;
        if !same_public_key(&existing_key, &incoming) {
            // Truncation collision — refuse, never overwrite (contract §1.1).
            return Err("identity_key_collision".to_string());
        }
        if existing.path == entry.path {
            return Ok(());
        }
        return Err("identity_key_already_registered".to_string());
    }
    if store
        .keys
        .iter()
        .any(|k| k.path.is_some() && k.path == entry.path)
    {
        return Err("identity_key_path_already_registered".to_string());
    }
    store.keys.push(entry);
    Ok(())
}

/// Remove a key entry, validating ALL references FIRST — on any refusal the
/// store is untouched (the caller must never persist a half-applied
/// removal). Refuses while a device binding or the default still references
/// the key.
pub fn remove_entry(store: &mut RegistryStore, key_id: &str) -> Result<(), String> {
    if !store.keys.iter().any(|k| k.key_id == key_id) {
        return Err("identity_key_not_found".to_string());
    }
    let bound: Vec<(String, String)> = store
        .bindings
        .iter()
        .flat_map(|(scope, devices)| {
            devices
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys())
                .filter_map(move |device| {
                    let bound_key = devices.as_object().unwrap()[device]["key_id"].as_str()?;
                    (bound_key == key_id).then(|| (scope.clone(), device.clone()))
                })
        })
        .collect();
    if !bound.is_empty() {
        return Err(format!(
            "identity_key_in_use: {} device binding(s) still reference this key — clear them first",
            bound.len()
        ));
    }
    if store.default_key_id.as_deref() == Some(key_id) && store.keys.len() > 1 {
        return Err("identity_default_key_in_use: set another default first".to_string());
    }
    let was_explicit_default = store.default_key_id.as_deref() == Some(key_id);
    let was_implicit_default = store.default_key_id.is_none() && store.keys.len() == 1;
    store.keys.retain(|k| k.key_id != key_id);
    if was_explicit_default {
        store.default_key_id = None;
    }
    if was_explicit_default || was_implicit_default {
        // The state followers land in (lone entry, auto, or empty) is a
        // DIFFERENT effective identity — re-version them.
        bump_default_version(store);
    }
    Ok(())
}

// ─── legacy migration (contract §3) ──────────────────────────────────────────

/// Outcome of [`migrate_legacy_custom_key`].
#[derive(Debug, PartialEq)]
pub enum MigrationOutcome {
    /// Registry already present — nothing to do (idempotent re-entry).
    AlreadyMigrated,
    /// No legacy custom key; the install is (still) pure auto-detect. The
    /// registry stays EMPTY — no file reads, no writes, zero behavior change.
    PureAuto,
    /// The legacy custom key FILE is missing, unparsable, or drifted: the
    /// pair is left untouched and the registry stays empty. `reason` is the
    /// file-level error (key_file_unavailable / key_file_invalid /
    /// identity_key_changed) NORMAL identity use must surface — falling
    /// through to auto-detection would silently sign with (or generate!) a
    /// different identity, violating contract §3 (codex round 4, finding
    /// 1). Only the explicit recovery flows (re-confirm a new file, clear
    /// the registration) continue past this.
    LegacyUnavailable { reason: String },
    /// The legacy two-key custom entry became a single explicit registry
    /// entry. `pubkey_ssh` is the contract assertion that migration never
    /// rotates an identity.
    Migrated { pubkey_ssh: String },
}

/// Migrate the legacy `identity_custom_key_path`/`identity_custom_key_pubkey`
/// pair into a single registry entry (contract §3).
///
/// Rules, in order:
/// 1. A registry already on disk wins — legacy keys are ignored from here on
///    but NOT deleted (a downgraded omtn binary must find them, or it would
///    silently fall back to auto-detect and change the device identity).
/// 2. No legacy entry → `PureAuto`, no writes at all. A HALF-written pair
///    (one key set, the other missing) is config corruption → refuse; it
///    must never degrade to "no identity" and auto-generate a replacement.
/// 3. Drift (the live file's public key diverging from the confirmed one) is
///    reported BEFORE anything is written — 漂移检测优先于迁移完成 — and is
///    judged on the KEY, not the rendered line (an encrypted file exposes its
///    public key without the comment; the decrypted key carries it).
/// 4. Success = one explicit entry + default stays null (single-key implicit
///    default). The public key is unchanged by construction.
///
/// `read_key_file` is supplied by the shell because the legacy pair names a
/// path an OLD config stored: that read may run under the config write lock,
/// so it must be the shell's bounded one (regular files only, capped — a
/// FIFO or an endless file must not stall every other config writer; codex
/// round 2, issue #16 W5-03). This module stays free of shell I/O helpers.
pub fn migrate_legacy_custom_key_with(
    cfg: &mut serde_json::Value,
    read_key_file: impl Fn(&Path) -> Result<String, String>,
) -> Result<MigrationOutcome, String> {
    if !registry_entries_strict(cfg)?.is_empty() {
        return Ok(MigrationOutcome::AlreadyMigrated);
    }
    // The legacy fields must be strings when present — a non-string value
    // is JSON-level CORRUPTION, never "absent": reading it as absent would
    // classify a broken install as pure-auto and fall through to the auto
    // key (codex round 5, finding 2).
    for field in ["identity_custom_key_path", "identity_custom_key_pubkey"] {
        match cfg.get(field) {
            None | Some(serde_json::Value::Null) | Some(serde_json::Value::String(_)) => {}
            Some(other) => {
                return Err(format!(
                    "identity config corrupt: {field} is {other}, expected a string"
                ))
            }
        }
    }
    let path = cfg["identity_custom_key_path"].as_str().map(str::to_string);
    let confirmed = cfg["identity_custom_key_pubkey"]
        .as_str()
        .map(str::to_string);
    match (&path, &confirmed) {
        (None, None) => return Ok(MigrationOutcome::PureAuto),
        // Empty strings mean "cleared" — behave like absent (the legacy
        // reader treats both-empty the same way).
        (Some(p), None) if p.trim().is_empty() => return Ok(MigrationOutcome::PureAuto),
        (None, Some(c)) if c.trim().is_empty() => return Ok(MigrationOutcome::PureAuto),
        (Some(p), Some(c)) if p.trim().is_empty() && c.trim().is_empty() => {
            return Ok(MigrationOutcome::PureAuto)
        }
        (Some(p), Some(c)) if !p.trim().is_empty() && !c.trim().is_empty() => {}
        _ => {
            return Err(
                "identity config corrupt: identity_custom_key_path/pubkey must be set together"
                    .to_string(),
            )
        }
    }
    let path = path.expect("matched above");
    let confirmed = confirmed.expect("matched above");

    // FILE-level failures are recoverable states, not config corruption:
    // record them and move on with an EMPTY registry (pair untouched), so
    // the explicit recovery flows stay reachable. Only a JSON-level problem
    // (below) is a hard error.
    let pem = match read_key_file(std::path::Path::new(&path)) {
        Ok(pem) => pem,
        Err(reason) => {
            tracing::warn!(
                "identity: legacy custom key file unreadable at {path} ({reason}); leaving it unmigrated"
            );
            return Ok(MigrationOutcome::LegacyUnavailable { reason });
        }
    };
    let key = match ssh_key::PrivateKey::from_openssh(pem.as_str()) {
        Ok(key) => key,
        Err(e) => {
            tracing::warn!("identity: legacy custom key file unparsable at {path}: {e}");
            return Ok(MigrationOutcome::LegacyUnavailable {
                reason: format!(
                    "key_file_invalid: the registered key file is unreadable: {path}: {e}"
                ),
            });
        }
    };
    if !is_terminal_identity_algorithm(&key.algorithm()) {
        tracing::warn!(
            "identity: legacy custom key file at {path} uses an unsupported identity algorithm"
        );
        return Ok(MigrationOutcome::LegacyUnavailable {
            reason: format!(
                "key_file_invalid: the registered key file uses an unsupported identity algorithm: {path}"
            ),
        });
    }
    let live_pubkey = key
        .public_key()
        .to_openssh()
        .map_err(|e| format!("key_file_invalid: failed to encode public key: {e}"))?;
    // Compare on the KEY, not the rendered line (comment asymmetry between
    // encrypted-file and decrypted public lines).
    let confirmed_key = ssh_key::PublicKey::from_openssh(&confirmed).map_err(|e| {
        format!("identity config corrupt: legacy confirmed public key unparsable: {e}")
    })?;
    if !same_public_key(key.public_key(), &confirmed_key) {
        tracing::warn!("identity: legacy custom key file {path} drifted from its confirmed key; leaving it unmigrated for explicit recovery");
        return Ok(MigrationOutcome::LegacyUnavailable {
            reason: format!(
                "identity_key_changed: the registered key file {path} no longer holds the confirmed public key — re-confirm it in Settings"
            ),
        });
    }
    let key_id = key_id_from_pubkey(key.public_key())?;

    let mut store = read_store(cfg)?;
    register_entry(
        &mut store,
        IdentityKeyEntry {
            key_id,
            path: Some(path.clone()),
            pubkey_ssh: confirmed,
            comment: "migrated custom key".to_string(),
            created_at: now_unix(),
        },
    )?;
    validate_invariants(&store)?;
    write_store_to_config(cfg, &store);
    Ok(MigrationOutcome::Migrated {
        pubkey_ssh: live_pubkey,
    })
}

/// The form this module's own host tests use: a plain file read (they write
/// ordinary temp files). Production shells call the `_with` variant with
/// their bounded reader.
#[cfg(test)]
pub fn migrate_legacy_custom_key(cfg: &mut serde_json::Value) -> Result<MigrationOutcome, String> {
    migrate_legacy_custom_key_with(cfg, |path| {
        std::fs::read_to_string(path).map_err(|e| {
            format!("key_file_unavailable: failed to read the registered key file: {e}")
        })
    })
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ─── shared test vectors (contract §1.1: JS 与 Rust 共用) ─────────────────────
//
// The JS side (web/src/js) lands the same vectors when it starts deriving
// keyId (B2-a step 3). Vector definition: raw Ed25519 public key of `0x01
// repeated 32 times`, wrapped in the ssh-ed25519 wire format; the expected
// keyId is pinned in the tests below. Do not regenerate — the JS side will
// hardcode the same expectation.

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_key::private::{Ed25519Keypair, KeypairData};

    /// Deterministic ssh-ed25519 wire blob for a raw 32-byte public key
    /// (mirrors web/src/js/__tests__ e2e_identity_snapshot.test.js sshLine).
    fn wire_blob(raw32: &[u8; 32]) -> Vec<u8> {
        let alg = b"ssh-ed25519";
        let mut wire = Vec::with_capacity(4 + alg.len() + 4 + 32);
        wire.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        wire.extend_from_slice(alg);
        wire.extend_from_slice(&32u32.to_be_bytes());
        wire.extend_from_slice(raw32);
        wire
    }

    /// The REAL derived keyId for a fixture name — fixtures must satisfy
    /// the keyId↔public-key invariant like production data does.
    fn kid(name: &str) -> String {
        let seed = name.bytes().fold(0u8, |acc, b| acc.wrapping_add(b));
        key_id_from_pubkey(&ssh_key::PublicKey::from_openssh(&real_pubkey_line(seed)).unwrap())
            .unwrap()
    }

    fn entry_with_key_id(name: &str) -> IdentityKeyEntry {
        // register_entry verifies the full public key → real parsable lines,
        // deterministic per keyId (distinct names = distinct keys).
        let seed = name.bytes().fold(0u8, |acc, b| acc.wrapping_add(b));
        let pubkey_ssh = real_pubkey_line(seed);
        IdentityKeyEntry {
            key_id: kid(name),
            path: Some(format!("/keys/{name}")),
            pubkey_ssh,
            comment: "test".to_string(),
            created_at: 1_700_000_000,
        }
    }

    /// A REAL parsable ssh-ed25519 public line, deterministically derived
    /// from a raw 32-byte key — so full-key comparisons in tests are honest.
    fn real_pubkey_line(seed: u8) -> String {
        let alg = b"ssh-ed25519";
        let mut wire = Vec::with_capacity(4 + alg.len() + 4 + 32);
        wire.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        wire.extend_from_slice(alg);
        wire.extend_from_slice(&32u32.to_be_bytes());
        wire.extend_from_slice(&[seed; 32]);
        use base64::Engine;
        format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(&wire)
        )
    }

    // ── keyId vectors ──

    #[test]
    fn key_id_matches_the_frozen_vector() {
        // Shared vector: raw public key 0x01 * 32. JS side must produce the
        // exact same string (contract §1.1).
        let raw = [0x01u8; 32];
        assert_eq!(
            key_id_from_wire_blob(&wire_blob(&raw)),
            "RXm_ruZ0eTzRXKwi1AQEDw"
        );
        // Padding stays off (22 chars), URL-safe alphabet.
        let id = key_id_from_wire_blob(&wire_blob(&[0u8; 32]));
        assert_eq!(id.len(), 22);
        assert!(!id.contains(['=', '+', '/']));
    }

    #[test]
    fn key_id_ignores_the_comment() {
        let with_comment = format!("{} omt@host", real_pubkey_line(7));
        let parsed = ssh_key::PublicKey::from_openssh(&with_comment).unwrap();
        assert_eq!(
            key_id_from_pubkey(&parsed).unwrap(),
            key_id_from_wire_blob(&wire_blob(&[7u8; 32]))
        );
    }

    // ── invariants ──

    #[test]
    fn multiple_keys_without_default_is_invalid() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("k1")).unwrap();
        register_entry(&mut store, entry_with_key_id("k2")).unwrap();
        assert!(validate_invariants(&store).is_err());
        store.default_key_id = Some(kid("k1"));
        assert!(validate_invariants(&store).is_ok());
    }

    #[test]
    fn default_must_point_at_a_registered_key() {
        let store = RegistryStore {
            default_key_id: Some("ghost".to_string()),
            ..Default::default()
        };
        assert!(validate_invariants(&store).is_err());
    }

    // ── registration (full-key identity) ──

    #[test]
    fn register_refuses_truncation_collision_on_the_full_key() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("same")).unwrap();
        // Same keyId, DIFFERENT full public key → collision, refuse.
        let mut clash = entry_with_key_id("same");
        clash.pubkey_ssh = real_pubkey_line(0xBB);
        clash.path = Some("/elsewhere".to_string());
        assert_eq!(
            register_entry(&mut store, clash).unwrap_err(),
            "identity_key_collision"
        );
        // Same keyId + same full key + same path → idempotent no-op
        // (comment differences are NOT a different key).
        let mut same = entry_with_key_id("same");
        same.comment = "other comment".to_string();
        assert!(register_entry(&mut store, same).is_ok());
        assert_eq!(store.keys.len(), 1);
    }

    #[test]
    fn register_refuses_a_second_entry_for_the_same_path() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("k1")).unwrap();
        let mut other = entry_with_key_id("k2");
        other.path = store.keys[0].path.clone();
        assert_eq!(
            register_entry(&mut store, other).unwrap_err(),
            "identity_key_path_already_registered"
        );
    }

    // ── version model: one rule for every state transition ──

    #[test]
    fn follow_bind_clear_follow_never_replays_an_old_snapshot() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("kA")).unwrap();
        register_entry(&mut store, entry_with_key_id("kB")).unwrap();
        store.default_key_id = Some(kid("kA"));
        let scope = "AQEBAQEBAQEBAQEBAQEBAQ"; // canonical base64url of 16×0x01
        let device = "dev-1";

        // 1. Following A: a snapshot pins (A, v_follow).
        let (key, v_follow) = effective_binding(&store, scope, device);
        assert_eq!(key.as_deref(), Some(kid("kA").as_str()));
        assert_eq!(
            validate_snapshot(&store, scope, device, Some(kid("kA").as_str()), v_follow).unwrap(),
            kid("kA")
        );

        // 2. Bind to B.
        set_binding(&mut store, scope, device, &kid("kB")).unwrap();
        assert_eq!(
            validate_snapshot(&store, scope, device, Some(kid("kA").as_str()), v_follow)
                .unwrap_err(),
            "identity_binding_changed"
        );

        // 3. Clear — back to following A. The OLD following snapshot must
        //    NOT resurrect: the device counter survived the clear.
        clear_binding(&mut store, scope, device).unwrap();
        let (key, v_clear) = effective_binding(&store, scope, device);
        assert_eq!(key.as_deref(), Some(kid("kA").as_str()));
        assert!(
            v_clear > v_follow,
            "clear must re-version the following state"
        );
        assert_eq!(
            validate_snapshot(&store, scope, device, Some(kid("kA").as_str()), v_follow)
                .unwrap_err(),
            "identity_binding_changed"
        );

        // 4. Re-bind A (A→B→A on the binding): continues forward.
        let v_re = set_binding(&mut store, scope, device, &kid("kA")).unwrap();
        assert!(v_re > v_clear);
        assert_eq!(
            validate_snapshot(&store, scope, device, Some(kid("kA").as_str()), v_follow)
                .unwrap_err(),
            "identity_binding_changed"
        );
    }

    #[test]
    fn default_switch_re_versions_followers_even_in_unseen_scopes() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("kA")).unwrap();
        register_entry(&mut store, entry_with_key_id("kB")).unwrap();
        store.default_key_id = Some(kid("kA"));
        // A scope native has NEVER written — a follower there pins
        // (kA, default_version=0).
        let unseen = "AgICAgICAgICAgICAgICAg";

        let (key, v_before) = effective_binding(&store, unseen, "dev-9");
        assert_eq!(key.as_deref(), Some(kid("kA").as_str()));
        assert_eq!(v_before, 0);

        // Default A→B→A: both switches must be observable by the unseen
        // follower (version moves), even though keyId returns to kA.
        set_default_key(&mut store, &kid("kB")).unwrap();
        let (key, v_b) = effective_binding(&store, unseen, "dev-9");
        assert_eq!(key.as_deref(), Some(kid("kB").as_str()));
        assert!(v_b > v_before);
        set_default_key(&mut store, &kid("kA")).unwrap();
        let (key, v_a2) = effective_binding(&store, unseen, "dev-9");
        assert_eq!(key.as_deref(), Some(kid("kA").as_str()));
        assert!(v_a2 > v_b);
        // The stale (kA, 0) snapshot from before the round trip is dead.
        assert_eq!(
            validate_snapshot(&store, unseen, "dev-9", Some(kid("kA").as_str()), v_before)
                .unwrap_err(),
            "identity_binding_changed"
        );
        // Even WITHOUT a pinned keyId, the version alone kills it.
        assert_eq!(
            validate_snapshot(&store, unseen, "dev-9", None, v_before).unwrap_err(),
            "identity_binding_changed"
        );
    }

    #[test]
    fn implicit_single_entry_is_the_follow_key_for_context_calls() {
        // Migration shape: { keys: [A], default: null }. A context snapshot
        // pinning keyId=A must validate; WITHOUT context it must resolve the
        // SAME entry — never the auto-detect path.
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("kA")).unwrap();
        let (key, version) = effective_binding(&store, "AwMDAwMDAwMDAwMDAwMDAw", "dev-1");
        assert_eq!(
            key.as_deref(),
            Some(kid("kA").as_str()),
            "lone entry is the implicit default"
        );
        assert_eq!(
            validate_snapshot(
                &store,
                "AwMDAwMDAwMDAwMDAwMDAw",
                "dev-1",
                Some(kid("kA").as_str()),
                version
            )
            .unwrap(),
            kid("kA")
        );
        // An unseen scope resolves the same implicit key.
        let (key, _) = effective_binding(&store, "BAQEBAQEBAQEBAQEBAQEBA", "dev-2");
        assert_eq!(key.as_deref(), Some(kid("kA").as_str()));
    }

    #[test]
    fn snapshot_against_unregistered_effective_key_reports_key_not_found() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("kA")).unwrap();
        store.default_key_id = Some(kid("kA"));
        let scope = "BQUFBQUFBQUFBQUFBQUFBQ";
        // Simulate registry damage: default points at a removed key.
        store.keys.clear();
        assert_eq!(
            validate_snapshot(&store, scope, "dev", Some(kid("kA").as_str()), 0).unwrap_err(),
            "identity_key_not_found"
        );
    }

    #[test]
    fn empty_registry_snapshots_resolve_to_the_auto_key() {
        let store = RegistryStore::default();
        let scope = "AgICAgICAgICAgICAgICAg";
        assert_eq!(
            validate_snapshot(&store, scope, "dev", None, 0).unwrap(),
            "",
            "truly empty registry = pure-auto single-key mode"
        );
        // A pinned keyId against an empty registry can only be stale.
        assert_eq!(
            validate_snapshot(&store, scope, "dev", Some(kid("kA").as_str()), 0).unwrap_err(),
            "identity_key_not_found"
        );
    }

    #[test]
    fn set_default_key_no_bump_pins_without_reversioning() {
        // The registration fixup arm: None→Some(previous) moves no (scope,
        // device) effective binding, so nothing may be re-versioned —
        // otherwise every following page's snapshot goes stale as
        // identity_binding_changed right after a successful import/generate
        // of a second key, even though the effective key never moved.
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("kA")).unwrap();
        register_entry(&mut store, entry_with_key_id("kB")).unwrap();
        let scope = "AgICAgICAgICAgICAgICAg";
        set_binding(&mut store, scope, "dev-bound", &kid("kB")).unwrap();
        let before = store.clone();

        set_default_key_no_bump(&mut store, &kid("kA")).unwrap();
        assert_eq!(store.default_key_id.as_deref(), Some(kid("kA").as_str()));
        assert_eq!(store.default_version, before.default_version);
        assert_eq!(store.binding_versions, before.binding_versions);
        assert_eq!(store.bindings, before.bindings);
        // Follower snapshots taken before the pin still validate.
        let version = effective_version(&before, scope, "dev-fresh");
        assert_eq!(
            validate_snapshot(&store, scope, "dev-fresh", Some(kid("kA").as_str()), version)
                .unwrap(),
            kid("kA")
        );

        // Unregistered keyIds stay refused.
        assert_eq!(
            set_default_key_no_bump(&mut store, "missing").unwrap_err(),
            "identity_key_not_found"
        );

        // A REAL switch still re-versions the world (set_default_key keeps
        // its bump — the fixup must not weaken the guard).
        set_default_key(&mut store, &kid("kB")).unwrap();
        assert!(store.default_version > before.default_version);
        assert_eq!(
            validate_snapshot(&store, scope, "dev-fresh", Some(kid("kA").as_str()), version)
                .unwrap_err(),
            "identity_binding_changed"
        );
    }

    #[test]
    fn scope_and_device_validation() {
        assert!(validate_scope("AAAAAAAAAAAAAAAAAAAAAA").is_ok());
        assert!(validate_scope("AQEBAQEBAQEBAQEBAQEBAQ").is_ok());
        assert!(validate_scope("short").is_err());
        assert!(validate_scope("!!!!!!!!!!!!!!!!!!!!!!").is_err());
        assert!(validate_device_id("dev-1").is_ok());
        assert!(validate_device_id("").is_err());
        assert!(validate_device_id("a b").is_err());
        assert!(validate_device_id(&"x".repeat(129)).is_err());
    }

    // ── removal reference-safety ──

    #[test]
    fn remove_entry_rejects_while_referenced_and_never_mutates_on_failure() {
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("kA")).unwrap();
        register_entry(&mut store, entry_with_key_id("kB")).unwrap();
        store.default_key_id = Some(kid("kA"));
        set_binding(&mut store, "AgICAgICAgICAgICAgICAg", "dev-1", &kid("kB")).unwrap();
        let snapshot = store.clone();

        // Bound key: refuse, store untouched.
        assert!(remove_entry(&mut store, &kid("kB")).is_err());
        assert_eq!(store.keys.len(), snapshot.keys.len());
        assert_eq!(store.default_key_id, snapshot.default_key_id);
        assert_eq!(
            store.binding_versions, snapshot.binding_versions,
            "a refused removal must not touch the counters"
        );

        // Default with another key present: refuse, store untouched.
        assert!(remove_entry(&mut store, &kid("kA")).is_err());
        assert_eq!(store.keys.len(), snapshot.keys.len());
        assert_eq!(store.default_key_id, snapshot.default_key_id);

        // Clear the binding, set another default → removable.
        clear_binding(&mut store, "AgICAgICAgICAgICAgICAg", "dev-1").unwrap();
        set_default_key(&mut store, &kid("kB")).unwrap();
        remove_entry(&mut store, &kid("kA")).unwrap();
        assert_eq!(store.keys.len(), 1);
    }

    // ── migration ──

    fn write_key_file(dir: &std::path::Path, name: &str) -> (String, String) {
        use rand_core::OsRng;
        let keypair = Ed25519Keypair::random(&mut OsRng);
        let key =
            ssh_key::PrivateKey::new(KeypairData::Ed25519(keypair), "migration-test").unwrap();
        let pubkey = key.public_key().to_openssh().unwrap();
        let path = dir.join(name);
        std::fs::write(
            &path,
            key.to_openssh(ssh_key::LineEnding::LF).unwrap().as_bytes(),
        )
        .unwrap();
        (path.display().to_string(), pubkey)
    }

    #[test]
    fn migration_turns_the_legacy_pair_into_one_entry_and_keeps_legacy_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let (path, pubkey) = write_key_file(dir.path(), "custom_key");
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": path,
            "identity_custom_key_pubkey": pubkey,
        });

        match migrate_legacy_custom_key(&mut cfg).unwrap() {
            MigrationOutcome::Migrated { pubkey_ssh } => {
                assert_eq!(pubkey_ssh, pubkey, "migration never rotates the identity");
            }
            other => panic!("expected Migrated, got {other:?}"),
        }
        let store = read_store(&cfg).unwrap();
        assert_eq!(store.keys.len(), 1);
        assert_eq!(store.keys[0].pubkey_ssh, pubkey);
        assert_eq!(store.keys[0].path.as_deref(), Some(path.as_str()));
        assert_eq!(store.default_key_id, None, "single key = implicit default");
        // Legacy keys survive for native-downgrade coherence.
        assert_eq!(cfg["identity_custom_key_path"], path.as_str());
        assert_eq!(cfg["identity_custom_key_pubkey"], pubkey.as_str());
    }

    #[test]
    fn migration_is_idempotent_and_registry_wins_over_legacy() {
        let mut cfg = serde_json::json!({
            "identity_keys": [{
                "key_id": "k1", "path": "/k1", "pubkey_ssh": "ssh-ed25519 AAAA",
                "comment": "c", "created_at": 1
            }],
            "identity_custom_key_path": "/stale",
            "identity_custom_key_pubkey": "ssh-ed25519 AAAA_stale",
        });
        assert_eq!(
            migrate_legacy_custom_key(&mut cfg).unwrap(),
            MigrationOutcome::AlreadyMigrated
        );
        assert_eq!(registry_entries_strict(&cfg).unwrap().len(), 1);
    }

    #[test]
    fn pure_auto_installs_migrate_to_an_empty_registry_with_no_writes() {
        let before = serde_json::json!({ "web_base_url": "https://omt.example.com" });
        let mut cfg = before.clone();
        assert_eq!(
            migrate_legacy_custom_key(&mut cfg).unwrap(),
            MigrationOutcome::PureAuto
        );
        assert_eq!(cfg, before, "PureAuto must not touch the config at all");
        // Cleared (empty-string) halves behave like absent.
        let mut cfg = serde_json::json!({ "identity_custom_key_path": "" });
        assert_eq!(
            migrate_legacy_custom_key(&mut cfg).unwrap(),
            MigrationOutcome::PureAuto
        );
    }

    #[test]
    fn a_half_written_legacy_pair_is_corruption_not_pure_auto() {
        // One half set → refuse; degrading to PureAuto could auto-generate a
        // replacement identity (contract §3 forbids).
        let mut cfg = serde_json::json!({ "identity_custom_key_path": "/only-path" });
        let err = migrate_legacy_custom_key(&mut cfg).unwrap_err();
        assert!(err.contains("corrupt"), "unexpected: {err}");
        assert!(cfg.get("identity_keys").is_none());
    }

    #[test]
    fn migration_leaves_broken_files_unmigrated_without_failing() {
        // A broken legacy FILE is a recoverable state, not config corruption:
        // migration records it and proceeds with an empty registry, so the
        // explicit recovery flows (re-confirm / clear) stay reachable
        // (codex round 3, finding 6).
        let dir = tempfile::TempDir::new().unwrap();
        let (path, _pubkey) = write_key_file(dir.path(), "confirmed");
        let (_swap_path, swap_pubkey) = write_key_file(dir.path(), "swapped");

        // Drift: the live file no longer holds the confirmed key.
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": path,
            "identity_custom_key_pubkey": swap_pubkey,
        });
        let outcome = migrate_legacy_custom_key(&mut cfg).unwrap();
        assert!(
            matches!(outcome, MigrationOutcome::LegacyUnavailable { ref reason }
                if reason.starts_with("identity_key_changed")),
            "expected drift LegacyUnavailable, got {outcome:?}"
        );
        assert!(cfg.get("identity_keys").is_none(), "drift must not migrate");
        assert_eq!(
            cfg["identity_custom_key_path"],
            path.as_str(),
            "the pair stays for explicit recovery"
        );

        // Missing file: same class.
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": "/definitely/missing/key",
            "identity_custom_key_pubkey": "ssh-ed25519 AAAA",
        });
        let outcome = migrate_legacy_custom_key(&mut cfg).unwrap();
        assert!(
            matches!(outcome, MigrationOutcome::LegacyUnavailable { ref reason }
                if reason.starts_with("key_file_unavailable")),
            "expected missing-file LegacyUnavailable, got {outcome:?}"
        );
        assert!(cfg.get("identity_keys").is_none());

        // Garbage file: same class.
        let garbage = dir.path().join("garbage");
        std::fs::write(&garbage, "not a key\n").unwrap();
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": garbage.display().to_string(),
            "identity_custom_key_pubkey": "ssh-ed25519 AAAA",
        });
        let outcome = migrate_legacy_custom_key(&mut cfg).unwrap();
        assert!(
            matches!(outcome, MigrationOutcome::LegacyUnavailable { ref reason }
                if reason.starts_with("key_file_invalid")),
            "expected garbage-file LegacyUnavailable, got {outcome:?}"
        );
    }

    #[test]
    fn migration_drift_check_ignores_comment_only_edits() {
        let dir = tempfile::TempDir::new().unwrap();
        let (path, pubkey) = write_key_file(dir.path(), "confirmed");
        // Re-render the same key with a different comment → NOT drift.
        let pem = std::fs::read_to_string(&path).unwrap();
        let key = ssh_key::PrivateKey::from_openssh(&pem).unwrap();
        let renamed = ssh_key::PrivateKey::new(
            match key.key_data() {
                KeypairData::Ed25519(kp) => KeypairData::Ed25519(Ed25519Keypair {
                    public: kp.public,
                    private: kp.private.clone(),
                }),
                other => panic!("unexpected key type {other:?}"),
            },
            "renamed-comment",
        )
        .unwrap();
        std::fs::write(
            &path,
            renamed
                .to_openssh(ssh_key::LineEnding::LF)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        let mut cfg = serde_json::json!({
            "identity_custom_key_path": path,
            "identity_custom_key_pubkey": pubkey,
        });
        assert!(matches!(
            migrate_legacy_custom_key(&mut cfg).unwrap(),
            MigrationOutcome::Migrated { .. }
        ));
    }

    // ── strict config reading ──

    #[test]
    fn corrupt_config_shapes_are_refused_not_treated_as_empty() {
        // Malformed identity_keys entries are corruption…
        let cfg = serde_json::json!({ "identity_keys": [{ "key_id": 42 }] });
        assert!(read_store(&cfg).is_err());
        // …a non-object bindings table too.
        let cfg = serde_json::json!({ "identity_key_bindings": "oops" });
        assert!(read_store(&cfg).is_err());
        // Absent keys are NOT corruption.
        let empty = serde_json::json!({});
        let store = read_store(&empty).unwrap();
        assert!(store.keys.is_empty());
        // A comment-differing pubkey line still parses as the same key.
        let cfg = serde_json::json!({ "identity_keys": [{
            "key_id": "k", "path": null,
            "pubkey_ssh": format!("{} user@host", real_pubkey_line(3)),
            "comment": "c", "created_at": 1 }] });
        assert_eq!(read_store(&cfg).unwrap().keys.len(), 1);
    }

    // ── config round-trip ──

    #[test]
    fn store_round_trips_through_the_config_value() {
        let mut cfg = serde_json::json!({});
        let mut store = RegistryStore::default();
        register_entry(&mut store, entry_with_key_id("k1")).unwrap();
        register_entry(&mut store, entry_with_key_id("k2")).unwrap();
        set_default_key(&mut store, &kid("k1")).unwrap();
        set_binding(&mut store, "AgICAgICAgICAgICAgICAg", "dev-1", &kid("k2")).unwrap();
        write_store_to_config(&mut cfg, &store);

        let reread = read_store(&cfg).unwrap();
        assert_eq!(reread.keys.len(), 2);
        assert_eq!(reread.default_key_id.as_deref(), Some(kid("k1").as_str()));
        assert_eq!(reread.default_version, 1);
        let (key, version) = effective_binding(&reread, "AgICAgICAgICAgICAgICAg", "dev-1");
        assert_eq!(key.as_deref(), Some(kid("k2").as_str()));
        // A bind must version ABOVE the state it replaced (follower saw
        // default_version 1) — version-only snapshots see the transition.
        assert_eq!(version, 2);
        // A merged config write (read-modify-write) keeps unrelated keys.
        cfg["web_base_url"] = serde_json::json!("https://omt.example.com");
        assert_eq!(read_store(&cfg).unwrap().keys.len(), 2);
    }
}
