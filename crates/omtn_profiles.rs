//! Multi-omts Profile registry core (issue #18), shared by the desktop and
//! mobile shells via `#[path]` mounting.
//!
//! The registry is deliberately a pure value layer: callers own the file (or
//! encrypted KV) I/O, the process write lock and the per-profile directory
//! layout. Everything here is "values in, values out" so the security
//! invariants are testable without a real config dir.
//!
//! Invariants pinned by this module:
//! - A profile id is `"default"` or `p_<32 lowercase hex>` — never reused.
//! - `web_base_url` is written once at creation and has NO mutator here
//!   (rename / recolor only). Pointing a profile at a new server requires a
//!   new profile, so old JWT / identity / TOFU state can never be inherited
//!   by a new address.
//! - The legacy `"default"` profile keeps `default_legacy` storage; every
//!   other profile is `webview_partition` (desktop) / `logical_prefix`
//!   (mobile). The registry never promotes or demotes a profile.
//! - Deletion is two-phase: `Deleting` hides the profile from every list and
//!   refuses access; the shell purges native/WebView state and only then
//!   removes the entry (`finish_delete`). A crash between the phases leaves
//!   the tombstone in place and the shell resumes purging on next start.

use serde::{Deserialize, Serialize};

pub const DEFAULT_PROFILE_ID: &str = "default";
pub const PROFILES_SCHEMA: u32 = 1;
/// Upper bound on configured profiles. The switcher is a human surface, not
/// a fleet console; a cap keeps menus and per-profile WebView contexts sane.
pub const MAX_PROFILES: usize = 16;

/// Where a profile's WebView state lives. Fixed at creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    /// Pre-multi-profile data: legacy `desktop.json` + the platform default
    /// WebView storage (no data_directory override). Only `"default"` may
    /// carry this mode.
    DefaultLegacy,
    /// OS-level WebView partition (desktop): its own data directory.
    WebviewPartition,
    /// Shared WebView origin with front-end key/IndexedDB prefixing
    /// (mobile).
    LogicalPrefix,
}

impl StorageMode {
    pub fn is_legacy(self) -> bool {
        matches!(self, StorageMode::DefaultLegacy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    #[default]
    Active,
    Deleting,
}

pub use omt_common::models::DirectDevice;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// Canonical omts API root, e.g. `https://omts.example.com/omt/`.
    /// Immutable after creation (see module docs).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub web_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_device: Option<DirectDevice>,
    /// Legacy device-network field ignored and pruned on load after removal of
    /// `omts` device networks in v5.2.0.
    #[serde(default, skip_serializing, rename = "network_name")]
    legacy_network_name: Option<String>,
    #[serde(default = "default_color")]
    pub color: String,
    pub storage_mode: StorageMode,
    #[serde(default = "initial_rev")]
    pub profile_rev: u64,
    #[serde(default)]
    pub lifecycle_state: LifecycleState,
    /// Unix seconds; 0 when an older registry omitted it.
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRegistry {
    /// Required: a store without a schema is treated as damaged (fail-closed),
    /// not as an empty first-run registry.
    pub schema: u32,
    /// Required for the same reason: `{"schema":1}` must not look like a
    /// legitimate empty first run (that would let old credentials/JWTs be
    /// re-bootstrapped against a different server).
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub last_active_profile_id: Option<String>,
    /// The profile the app opens on startup. `None` in registries written
    /// before this field existed — the built-in `"default"` profile wins in
    /// that case, so existing installs stop resuming whichever profile they
    /// created last.
    #[serde(default)]
    pub default_profile_id: Option<String>,
    /// False only before the very first profile exists. Once true it stays
    /// true even after every profile is deleted, so re-creating one is no
    /// longer the unconfirmed 0 → 1 bootstrap path. Required, for the same
    /// damaged-store reason as `profiles`.
    pub bootstrap_completed: bool,
}

fn initial_rev() -> u64 {
    1
}

fn default_color() -> String {
    PALETTE[0].to_string()
}

/// Stable, color-blind-friendly palette assigned round-robin on creation.
pub const PALETTE: [&str; 8] = [
    "#64e6a2", "#e6a964", "#6ea8e6", "#e670b0", "#b48ae6", "#e6d464", "#64c8e6", "#e68764",
];

impl Default for ProfileRegistry {
    fn default() -> Self {
        ProfileRegistry {
            schema: PROFILES_SCHEMA,
            profiles: Vec::new(),
            last_active_profile_id: None,
            default_profile_id: None,
            bootstrap_completed: false,
        }
    }
}

/// True when `id` has the only two legal shapes. `"default"` is the migrated
/// legacy profile; everything else is `p_` + 32 lowercase hex.
pub fn valid_profile_id(id: &str) -> bool {
    if id == DEFAULT_PROFILE_ID {
        return true;
    }
    let Some(hex) = id.strip_prefix("p_") else {
        return false;
    };
    hex.len() == 32
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Build a profile id from 16 random bytes (128 bits, `p_<hex>`). The caller
/// supplies entropy so this module stays dependency-free.
pub fn profile_id_from_bytes(bytes: &[u8; 16]) -> String {
    let mut out = String::with_capacity(34);
    out.push_str("p_");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Strip Unicode bidi control characters that can visually reorder a profile
/// name inside the native switcher / confirmation surface.
pub fn sanitize_profile_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(*c as u32, 0x202A..=0x202E | 0x2066..=0x2069))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Basic URL shape validation. The shell's `normalize_web_base_url` (which
/// enforces HTTPS and trims `index.html`) runs before this; this module only
/// rejects values that could never be a usable API root.
pub fn validate_web_base_url(url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("invalid server URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("server URL must use http:// or https://".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("server URL must include a host".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("server URL must not contain credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("server URL must not contain a query or fragment".to_string());
    }
    Ok(())
}

/// Validate the whole registry (shape + cross-field invariants). Callers treat
/// ANY error as fail-closed: no profile data is served from a damaged store.
pub fn validate_registry(reg: &ProfileRegistry) -> Result<(), String> {
    if reg.schema != PROFILES_SCHEMA {
        return Err(format!(
            "unsupported profiles schema {} (expected {})",
            reg.schema, PROFILES_SCHEMA
        ));
    }
    if reg.profiles.len() > MAX_PROFILES {
        return Err(format!(
            "too many profiles ({} > {MAX_PROFILES})",
            reg.profiles.len()
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for p in &reg.profiles {
        if !valid_profile_id(&p.id) {
            return Err(format!("invalid profile id {:?}", p.id));
        }
        if !seen.insert(p.id.as_str()) {
            return Err(format!("duplicate profile id {:?}", p.id));
        }
        if sanitize_profile_name(&p.name).is_empty() {
            return Err(format!("profile {:?} has an empty name", p.id));
        }
        match &p.direct_device {
            Some(device) if p.web_base_url.is_empty() => device.validate(),
            Some(_) => Err("a direct profile cannot also name a server".into()),
            None => validate_web_base_url(&p.web_base_url),
        }.map_err(|e| format!("profile {:?}: {e}", p.id))?;
        if p.profile_rev == 0 {
            return Err(format!("profile {:?} has zero profile_rev", p.id));
        }
        let legacy = p.storage_mode.is_legacy();
        if legacy != (p.id == DEFAULT_PROFILE_ID) {
            return Err(format!(
                "profile {:?} has invalid storage_mode {:?}",
                p.id, p.storage_mode
            ));
        }
        if legacy && p.lifecycle_state == LifecycleState::Deleting {
            return Err("the legacy default profile cannot be deleted in place".to_string());
        }
    }
    if let Some(active) = &reg.last_active_profile_id {
        let exists = reg
            .profiles
            .iter()
            .any(|p| &p.id == active && p.lifecycle_state == LifecycleState::Active);
        if !exists {
            return Err(format!("last_active_profile_id {active:?} is not an active profile"));
        }
    }
    if let Some(default) = &reg.default_profile_id {
        let exists = reg
            .profiles
            .iter()
            .any(|p| &p.id == default && p.lifecycle_state == LifecycleState::Active);
        if !exists {
            return Err(format!(
                "default_profile_id {default:?} is not an active profile"
            ));
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub fn parse_registry(raw: &str) -> Result<ProfileRegistry, String> {
    parse_registry_migrating(raw).map(|(reg, _)| reg)
}

/// Like [`parse_registry`], additionally reporting whether legacy
/// `network_name` profiles were retired/marked `Deleting` so callers can
/// immediately persist the migration and let the re-entrant purge delete
/// orphaned partitions and credentials.
pub fn parse_registry_migrating(raw: &str) -> Result<(ProfileRegistry, bool), String> {
    let mut reg: ProfileRegistry =
        serde_json::from_str(raw).map_err(|e| format!("corrupt profiles store: {e}"))?;
    let mut migrated = false;
    let mut retired_default = false;
    let mut kept = Vec::with_capacity(reg.profiles.len());
    for mut p in reg.profiles.drain(..) {
        if p.legacy_network_name.is_some() {
            migrated = true;
            if p.id == DEFAULT_PROFILE_ID {
                // The legacy default slot has no isolated partition directory;
                // remove it and lock bootstrap_completed so a new profile gets
                // a fresh webview_partition rather than reusing dirty storage.
                retired_default = true;
                continue;
            }
            // Non-default network profiles enter the standard re-entrant
            // Deleting tombstone state so desktop startup purges their
            // partition dir, network-token file, and macOS WKWebsiteDataStore.
            p.lifecycle_state = LifecycleState::Deleting;
            p.legacy_network_name = None;
        }
        kept.push(p);
    }
    reg.profiles = kept;
    if retired_default {
        reg.bootstrap_completed = true;
    }
    if migrated {
        let is_active = |id: &str, profiles: &[Profile]| {
            profiles
                .iter()
                .any(|p| p.id == id && p.lifecycle_state == LifecycleState::Active)
        };
        if reg
            .last_active_profile_id
            .as_deref()
            .is_some_and(|id| !is_active(id, &reg.profiles))
        {
            reg.last_active_profile_id = reg
                .profiles
                .iter()
                .find(|p| p.lifecycle_state == LifecycleState::Active)
                .map(|p| p.id.clone());
        }
        if reg
            .default_profile_id
            .as_deref()
            .is_some_and(|id| !is_active(id, &reg.profiles))
        {
            reg.default_profile_id = reg
                .profiles
                .iter()
                .find(|p| p.lifecycle_state == LifecycleState::Active)
                .map(|p| p.id.clone());
        }
    }
    validate_registry(&reg)?;
    Ok((reg, migrated))
}

pub fn serialize_registry(reg: &ProfileRegistry) -> Result<String, String> {
    validate_registry(reg)?;
    serde_json::to_string_pretty(reg).map_err(|e| e.to_string())
}

/// Active profiles in display order (deleting tombstones are hidden).
pub fn active_profiles(reg: &ProfileRegistry) -> Vec<&Profile> {
    reg.profiles
        .iter()
        .filter(|p| p.lifecycle_state == LifecycleState::Active)
        .collect()
}

pub fn find_profile<'a>(reg: &'a ProfileRegistry, id: &str) -> Option<&'a Profile> {
    reg.profiles
        .iter()
        .find(|p| p.id == id && p.lifecycle_state == LifecycleState::Active)
}

/// Create a new profile. `color` may be empty (palette round-robin). The id is
/// derived from caller-supplied entropy and must not collide.
pub fn add_profile(
    reg: &mut ProfileRegistry,
    id: String,
    name: &str,
    web_base_url: &str,
    storage_mode: StorageMode,
    created_at: i64,
) -> Result<Profile, String> {
    validate_web_base_url(web_base_url)?;
    insert_profile(reg, id, name, ProfileTarget::Server(web_base_url.into()), storage_mode, created_at)
}

pub fn add_direct_profile(
    reg: &mut ProfileRegistry,
    id: String,
    name: &str,
    device: DirectDevice,
    storage_mode: StorageMode,
    created_at: i64,
) -> Result<Profile, String> {
    device.validate()?;
    insert_profile(reg, id, name, ProfileTarget::Direct(device), storage_mode, created_at)
}

enum ProfileTarget {
    Server(String),
    Direct(DirectDevice),
}

fn insert_profile(
    reg: &mut ProfileRegistry,
    id: String,
    name: &str,
    target: ProfileTarget,
    storage_mode: StorageMode,
    created_at: i64,
) -> Result<Profile, String> {
    if !valid_profile_id(&id) {
        return Err(format!("invalid profile id {id:?}"));
    }
    if reg.profiles.iter().any(|p| p.id == id) {
        return Err(format!("profile id {id:?} already exists"));
    }
    if active_profiles(reg).len() >= MAX_PROFILES {
        return Err(format!("at most {MAX_PROFILES} profiles are supported"));
    }
    let name = sanitize_profile_name(name);
    if name.is_empty() {
        return Err("profile name must not be empty".to_string());
    }
    if storage_mode.is_legacy() != (id == DEFAULT_PROFILE_ID) {
        return Err("only the legacy default profile may use default_legacy storage".to_string());
    }
    let color = PALETTE[reg.profiles.len() % PALETTE.len()].to_string();
    let (web_base_url, direct_device) = match target {
        ProfileTarget::Server(url) => (url, None),
        ProfileTarget::Direct(device) => (String::new(), Some(device)),
    };
    let profile = Profile {
        id,
        name,
        web_base_url,
        direct_device,
        legacy_network_name: None,
        color,
        storage_mode,
        profile_rev: 1,
        lifecycle_state: LifecycleState::Active,
        created_at,
    };
    reg.profiles.push(profile.clone());
    reg.last_active_profile_id = Some(profile.id.clone());
    // The built-in default profile is the startup choice until the user
    // explicitly picks another one (registries from before the field existed
    // are repaired here on their next profile mutation).
    if profile.id == DEFAULT_PROFILE_ID {
        reg.default_profile_id = Some(profile.id.clone());
    }
    Ok(profile)
}

/// Rename / recolor only. The URL and storage mode are intentionally absent —
/// see the module docs.
pub fn update_profile_metadata(
    reg: &mut ProfileRegistry,
    id: &str,
    name: Option<&str>,
    color: Option<&str>,
) -> Result<(), String> {
    let profile = reg
        .profiles
        .iter_mut()
        .find(|p| p.id == id && p.lifecycle_state == LifecycleState::Active)
        .ok_or_else(|| "profile not found".to_string())?;
    if let Some(name) = name {
        let name = sanitize_profile_name(name);
        if name.is_empty() {
            return Err("profile name must not be empty".to_string());
        }
        profile.name = name;
    }
    if let Some(color) = color {
        let color = color.trim();
        if !is_hex_color(color) {
            return Err("profile color must be #rrggbb".to_string());
        }
        profile.color = color.to_ascii_lowercase();
    }
    Ok(())
}

fn same_direct_address(
    a: &std::net::SocketAddr,
    b: &std::net::SocketAddr,
) -> bool {
    a.port() == b.port() && a.ip().to_canonical() == b.ip().to_canonical()
}

/// Two direct endpoints collide when they dial the same target. DERP-only
/// endpoints all carry a placeholder address (`0.0.0.0:0` / `[::]:0`), so
/// those are compared by their canonical DERP node key instead.
fn direct_endpoint_conflicts(a: &DirectDevice, b: &DirectDevice) -> bool {
    if a.has_direct_address() {
        b.has_direct_address() && same_direct_address(&a.address, &b.address)
    } else if let Some(ts) = &a.tailscale {
        let key = ts.canonical_node_key_hex();
        !key.is_empty()
            && !b.has_direct_address()
            && b.tailscale
                .as_ref()
                .is_some_and(|other| other.canonical_node_key_hex() == key)
    } else {
        false
    }
}

/// Check that `id` names an active direct profile whose current endpoint is
/// exactly `expected`, and that replacing it with `endpoint` is valid.
/// Returns the profile index for in-place mutation.
pub fn validate_direct_device_update(
    reg: &ProfileRegistry,
    id: &str,
    expected: &DirectDevice,
    endpoint: &DirectDevice,
) -> Result<usize, String> {
    let index = reg
        .profiles
        .iter()
        .position(|p| p.id == id && p.lifecycle_state == LifecycleState::Active)
        .ok_or_else(|| "direct device not found".to_string())?;
    let profile = &reg.profiles[index];
    let current = profile
        .direct_device
        .as_ref()
        .ok_or_else(|| "only direct devices can be updated from the device list".to_string())?;
    if current != expected {
        return Err(
            "direct device changed since it was loaded; reload and retry".to_string(),
        );
    }
    if endpoint.fingerprint != expected.fingerprint {
        return Err("the device fingerprint cannot be changed".to_string());
    }
    endpoint.validate()?;
    let duplicate = reg.profiles.iter().enumerate().any(|(other_index, other)| {
        other_index != index
            && other.lifecycle_state == LifecycleState::Active
            && other
                .direct_device
                .as_ref()
                .is_some_and(|other_device| direct_endpoint_conflicts(endpoint, other_device))
    });
    if duplicate {
        return Err("device endpoint already exists in the local device list".to_string());
    }
    if expected.device_id() != endpoint.device_id() {
        return Err("cannot change direct device identity".into());
    }
    Ok(index)
}

/// Update a direct profile's endpoint in place, preserving every other field
/// (id, name, color, storage mode, timestamps, profile_rev) and leaving other
/// profiles, sessions and auth state untouched.
pub fn update_direct_device(
    reg: &mut ProfileRegistry,
    id: &str,
    expected: &DirectDevice,
    endpoint: DirectDevice,
) -> Result<(), String> {
    let index = validate_direct_device_update(reg, id, expected, &endpoint)?;
    reg.profiles[index].direct_device = Some(endpoint);
    Ok(())
}

fn is_hex_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn mark_deleting(reg: &mut ProfileRegistry, id: &str) -> Result<(), String> {
    if id == DEFAULT_PROFILE_ID {
        return Err("the legacy default profile cannot be deleted in place".to_string());
    }
    let profile = reg
        .profiles
        .iter_mut()
        .find(|p| p.id == id && p.lifecycle_state == LifecycleState::Active)
        .ok_or_else(|| "profile not found".to_string())?;
    profile.lifecycle_state = LifecycleState::Deleting;
    if reg.last_active_profile_id.as_deref() == Some(id) {
        reg.last_active_profile_id = active_profiles(reg).first().map(|p| p.id.clone());
    }
    if reg.default_profile_id.as_deref() == Some(id) {
        // Deleting the startup profile falls back to the built-in default
        // (or the first surviving profile on shells without one).
        reg.default_profile_id = find_profile(reg, DEFAULT_PROFILE_ID)
            .map(|p| p.id.clone())
            .or_else(|| active_profiles(reg).first().map(|p| p.id.clone()));
    }
    Ok(())
}

/// Remove the legacy `"default"` profile entry directly from the registry.
/// Unlike partitioned profiles, the legacy default shares the process default
/// WebView store and has no isolated `profiles/<id>` directory to purge via
/// tombstone; callers clear legacy config/auth state and notify live windows.
pub fn remove_legacy_default(reg: &mut ProfileRegistry) -> Result<(), String> {
    let before = reg.profiles.len();
    reg.profiles.retain(|p| p.id != DEFAULT_PROFILE_ID);
    if reg.profiles.len() == before {
        return Err("profile not found".to_string());
    }
    if reg.last_active_profile_id.as_deref() == Some(DEFAULT_PROFILE_ID) {
        reg.last_active_profile_id = active_profiles(reg).first().map(|p| p.id.clone());
    }
    if reg.default_profile_id.as_deref() == Some(DEFAULT_PROFILE_ID) {
        reg.default_profile_id = active_profiles(reg).first().map(|p| p.id.clone());
    }
    Ok(())
}

pub fn finish_delete(reg: &mut ProfileRegistry, id: &str) -> Result<(), String> {
    let before = reg.profiles.len();
    reg.profiles
        .retain(|p| !(p.id == id && p.lifecycle_state == LifecycleState::Deleting));
    if reg.profiles.len() == before {
        return Err("profile is not in the deleting state".to_string());
    }
    Ok(())
}

/// Profile ids in the Deleting tombstone state (the shell resumes purging).
pub fn pending_deletions(reg: &ProfileRegistry) -> Vec<String> {
    reg.profiles
        .iter()
        .filter(|p| p.lifecycle_state == LifecycleState::Deleting)
        .map(|p| p.id.clone())
        .collect()
}

/// The profile the app opens on startup. Explicit user choice first, then
/// the built-in `"default"` profile (so pre-field installs stop resuming the
/// last profile they happened to create), then any active profile.
pub fn default_profile_id(reg: &ProfileRegistry) -> Option<String> {
    reg.default_profile_id
        .as_deref()
        .filter(|id| find_profile(reg, id).is_some())
        .map(str::to_string)
        .or_else(|| {
            find_profile(reg, DEFAULT_PROFILE_ID)
                .map(|p| p.id.clone())
        })
        .or_else(|| active_profiles(reg).first().map(|p| p.id.clone()))
}

/// Mark an active profile as the one opened on startup.
pub fn set_default_profile(reg: &mut ProfileRegistry, id: &str) -> Result<(), String> {
    find_profile(reg, id).ok_or_else(|| "profile not found".to_string())?;
    reg.default_profile_id = Some(id.to_string());
    Ok(())
}

/// First-run migration input: a pre-multi-profile desktop stored exactly one
/// `web_base_url`. That value becomes the `"default"` profile (legacy storage)
/// so no existing login/TOFU state is disturbed.
pub fn migrate_legacy(
    legacy_web_base_url: Option<&str>,
    bootstrap_already_completed: bool,
    created_at: i64,
) -> Result<ProfileRegistry, String> {
    let mut reg = ProfileRegistry {
        bootstrap_completed: bootstrap_already_completed,
        ..ProfileRegistry::default()
    };
    if let Some(url) = legacy_web_base_url.filter(|u| !u.is_empty()) {
        add_profile(
            &mut reg,
            DEFAULT_PROFILE_ID.to_string(),
            "Default",
            url,
            StorageMode::DefaultLegacy,
            created_at,
        )?;
        reg.bootstrap_completed = true;
        reg.last_active_profile_id = Some(DEFAULT_PROFILE_ID.to_string());
    }
    validate_registry(&reg)?;
    Ok(reg)
}

/// Whether creating a profile is the unconfirmed first-run bootstrap
/// (`0 → 1`) or a trust-anchor change that must pass the confirm gate.
pub fn create_requires_confirm(reg: &ProfileRegistry) -> bool {
    reg.bootstrap_completed || !reg.profiles.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url() -> &'static str {
        "https://omts.example.com/omt/"
    }

    fn reg_with_default() -> ProfileRegistry {
        migrate_legacy(Some(url()), false, 1).unwrap()
    }

    fn new_id(byte: u8) -> String {
        profile_id_from_bytes(&[byte; 16])
    }

    #[test]
    fn profile_ids_are_default_or_128_bit_hex() {
        assert!(valid_profile_id("default"));
        assert!(valid_profile_id(&new_id(0)));
        assert!(valid_profile_id(&format!("p_{}", "a".repeat(32))));
        assert!(!valid_profile_id(""));
        assert!(!valid_profile_id("Default"));
        assert!(!valid_profile_id(&format!("p_{}", "A".repeat(32))));
        assert!(!valid_profile_id(&format!("p_{}", "a".repeat(31))));
        assert!(!valid_profile_id(&format!("p_{}", "g".repeat(32))));
        assert!(!valid_profile_id("p_../etc"));
    }

    #[test]
    fn legacy_migration_creates_the_default_profile() {
        let reg = reg_with_default();
        assert!(reg.bootstrap_completed);
        assert_eq!(reg.profiles.len(), 1);
        assert_eq!(reg.profiles[0].id, DEFAULT_PROFILE_ID);
        assert_eq!(reg.profiles[0].storage_mode, StorageMode::DefaultLegacy);
        assert_eq!(reg.last_active_profile_id.as_deref(), Some("default"));
        assert_eq!(reg.default_profile_id.as_deref(), Some("default"));
        validate_registry(&reg).unwrap();
    }

    #[test]
    fn startup_default_is_explicit_and_survives_reloads() {
        let mut reg = reg_with_default();
        let id = new_id(7);
        add_profile(
            &mut reg,
            id.clone(),
            "Staging",
            "https://staging.example.com/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        // Creating a profile no longer changes the startup profile.
        assert_eq!(default_profile_id(&reg).as_deref(), Some("default"));
        assert_eq!(
            parse_registry(&serialize_registry(&reg).unwrap())
                .unwrap()
                .default_profile_id
                .as_deref(),
            Some("default")
        );
        set_default_profile(&mut reg, &id).unwrap();
        validate_registry(&reg).unwrap();
        assert_eq!(default_profile_id(&reg).as_deref(), Some(id.as_str()));

        // Deleting the chosen startup profile falls back to the built-in one.
        mark_deleting(&mut reg, &id).unwrap();
        assert_eq!(default_profile_id(&reg).as_deref(), Some("default"));
    }

    #[test]
    fn legacy_registry_without_the_startup_field_defaults_to_default() {
        // last_active points at the partition profile (how the pre-field
        // registry behaved); startup must still pick the built-in default.
        let raw = r##"{"schema":1,"profiles":[
            {"id":"default","name":"Default","web_base_url":"https://a.example/","color":"#64e6a2","storage_mode":"default_legacy","profile_rev":1,"lifecycle_state":"active","created_at":1},
            {"id":"p_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","name":"SG","web_base_url":"https://b.example/","color":"#e6a964","storage_mode":"webview_partition","profile_rev":1,"lifecycle_state":"active","created_at":2}
        ],"last_active_profile_id":"p_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","bootstrap_completed":true}"##;
        let reg = parse_registry(raw).unwrap();
        assert_eq!(reg.default_profile_id, None);
        assert_eq!(default_profile_id(&reg).as_deref(), Some("default"));
    }

    #[test]
    fn dangling_startup_default_is_rejected() {
        let mut reg = reg_with_default();
        reg.default_profile_id = Some(new_id(9));
        assert!(validate_registry(&reg).is_err());
    }

    #[test]
    fn empty_first_run_has_no_profile_and_is_not_bootstrapped() {
        let reg = migrate_legacy(None, false, 1).unwrap();
        assert!(reg.profiles.is_empty());
        assert!(!reg.bootstrap_completed);
        assert!(!create_requires_confirm(&reg));
        // Deleted everything earlier: bootstrap stays completed and a new
        // profile must confirm again.
        let reg = ProfileRegistry {
            bootstrap_completed: true,
            ..ProfileRegistry::default()
        };
        assert!(create_requires_confirm(&reg));
    }

    #[test]
    fn url_is_immutable_through_metadata_updates() {
        let mut reg = reg_with_default();
        let before = reg.profiles[0].web_base_url.clone();
        update_profile_metadata(&mut reg, DEFAULT_PROFILE_ID, Some("Work"), Some("#ABCDEF"))
            .unwrap();
        assert_eq!(reg.profiles[0].name, "Work");
        assert_eq!(reg.profiles[0].color, "#abcdef");
        assert_eq!(reg.profiles[0].web_base_url, before);
        assert_eq!(reg.profiles[0].storage_mode, StorageMode::DefaultLegacy);
    }

    #[test]
    fn new_profiles_require_partition_storage_and_unique_ids() {
        let mut reg = reg_with_default();
        let id = new_id(1);
        add_profile(
            &mut reg,
            id.clone(),
            "Staging",
            "https://staging.example.com/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        assert_eq!(reg.profiles.len(), 2);
        assert_eq!(reg.last_active_profile_id.as_deref(), Some(id.as_str()));
        let dup = add_profile(
            &mut reg,
            id,
            "Other",
            "https://other.example.com/",
            StorageMode::WebviewPartition,
            3,
        )
        .unwrap_err();
        assert!(dup.contains("already exists"));
        let legacy_second = add_profile(
            &mut reg,
            new_id(2),
            "Legacy2",
            "https://other.example.com/",
            StorageMode::DefaultLegacy,
            3,
        )
        .unwrap_err();
        assert!(legacy_second.contains("default_legacy"));
    }

    #[test]
    fn deleting_hides_the_profile_then_removes_it() {
        let mut reg = reg_with_default();
        let id = new_id(1);
        add_profile(
            &mut reg,
            id.clone(),
            "Staging",
            "https://staging.example.com/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        mark_deleting(&mut reg, &id).unwrap();
        assert!(find_profile(&reg, &id).is_none());
        assert_eq!(pending_deletions(&reg), vec![id.clone()]);
        assert_eq!(reg.last_active_profile_id.as_deref(), Some("default"));
        finish_delete(&mut reg, &id).unwrap();
        assert!(reg.profiles.iter().all(|p| p.id != id));
        assert!(finish_delete(&mut reg, &id).is_err());
    }

    #[test]
    fn default_profile_cannot_be_deleted() {
        let mut reg = reg_with_default();
        assert!(mark_deleting(&mut reg, DEFAULT_PROFILE_ID).is_err());
    }

    #[test]
    fn remove_legacy_default_promotes_surviving_profile_or_empties_registry() {
        let mut reg = reg_with_default();
        let second = profile_id_from_bytes(&[7u8; 16]);
        add_profile(
            &mut reg,
            second.clone(),
            "Work",
            "https://work.example.com/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        reg.default_profile_id = Some(DEFAULT_PROFILE_ID.to_string());
        reg.last_active_profile_id = Some(DEFAULT_PROFILE_ID.to_string());

        remove_legacy_default(&mut reg).unwrap();
        assert!(find_profile(&reg, DEFAULT_PROFILE_ID).is_none());
        assert_eq!(reg.default_profile_id.as_deref(), Some(second.as_str()));
        assert_eq!(reg.last_active_profile_id.as_deref(), Some(second.as_str()));
        assert!(remove_legacy_default(&mut reg).is_err());

        let mut single = reg_with_default();
        remove_legacy_default(&mut single).unwrap();
        assert!(single.profiles.is_empty());
        assert_eq!(single.default_profile_id, None);
        assert_eq!(single.last_active_profile_id, None);
    }

    #[test]
    fn corrupt_or_inconsistent_registries_fail_closed() {
        assert!(parse_registry("not json").is_err());
        assert!(parse_registry(r#"{"schema":99,"profiles":[]}"#).is_err());
        // Duplicate ids.
        let dup = r#"{"schema":1,"profiles":[
            {"id":"p_11111111111111111111111111111111","name":"A","web_base_url":"https://a.example/","storage_mode":"webview_partition"},
            {"id":"p_11111111111111111111111111111111","name":"B","web_base_url":"https://b.example/","storage_mode":"webview_partition"}
        ]}"#;
        assert!(parse_registry(dup).is_err());
        // Non-default profile claiming legacy storage.
        let wrong_mode = r#"{"schema":1,"profiles":[
            {"id":"p_11111111111111111111111111111111","name":"A","web_base_url":"https://a.example/","storage_mode":"default_legacy"}
        ]}"#;
        assert!(parse_registry(wrong_mode).is_err());
        // Dangling last-active pointer.
        let dangling = r#"{"schema":1,"profiles":[],"last_active_profile_id":"default"}"#;
        assert!(parse_registry(dangling).is_err());
        assert!(serde_json::from_str::<ProfileRegistry>("{}").is_err());
        // A damaged store that only kept the schema must not look like a
        // legitimate empty first run (that would re-bootstrap old data).
        assert!(parse_registry(r#"{"schema":1}"#).is_err());
        assert!(parse_registry(r#"{"schema":1,"profiles":[]}"#).is_err());
        assert!(parse_registry(r#"{"schema":1,"profiles":[],"bootstrap_completed":true}"#).is_ok());
    }

    #[test]
    fn names_strip_bidi_controls() {
        let name = sanitize_profile_name("\u{202E}prod\u{2066} \u{202A}");
        assert_eq!(name, "prod");
        let mut reg = reg_with_default();
        assert!(update_profile_metadata(&mut reg, DEFAULT_PROFILE_ID, Some(" \u{202E} "), None).is_err());
    }

    #[test]
    fn registry_round_trips_through_json() {
        let mut reg = reg_with_default();
        add_profile(
            &mut reg,
            new_id(3),
            "Staging",
            "https://staging.example.com/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        let raw = serialize_registry(&reg).unwrap();
        assert_eq!(parse_registry(&raw).unwrap(), reg);
    }

    #[test]
    fn legacy_network_profiles_are_marked_deleting_and_pointers_repaired() {
        let legacy = r#"{
            "schema": 1,
            "bootstrap_completed": true,
            "default_profile_id": "p_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "last_active_profile_id": "p_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "profiles": [
                {
                    "id": "p_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Old Mesh",
                    "web_base_url": "https://mesh.example.com/",
                    "network_name": "team-dev",
                    "storage_mode": "webview_partition"
                },
                {
                    "id": "p_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Main",
                    "web_base_url": "https://omts.example.com/",
                    "storage_mode": "webview_partition"
                }
            ]
        }"#;
        let (reg, migrated) = parse_registry_migrating(legacy).unwrap();
        assert!(migrated);
        let active = active_profiles(&reg);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "p_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let deleting: Vec<String> = reg
            .profiles
            .iter()
            .filter(|p| p.lifecycle_state == LifecycleState::Deleting)
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(
            deleting,
            vec!["p_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()]
        );
        assert_eq!(
            reg.default_profile_id.as_deref(),
            Some("p_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert_eq!(
            reg.last_active_profile_id.as_deref(),
            Some("p_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        let reserialized = serialize_registry(&reg).unwrap();
        assert!(!reserialized.contains("network_name"));
    }

    fn direct(addr: &str, fingerprint: &str) -> DirectDevice {
        DirectDevice {
            address: addr.parse().unwrap(),
            fingerprint: fingerprint.to_string(),
            tailscale: None,
        }
    }

    fn derp(url: &str) -> omt_common::models::DerpServerSpec {
        omt_common::models::DerpServerSpec {
            url: url.to_string(),
            name: None,
            ip_derp: false,
            cert_sha256: None,
            sni: None,
            host_header: None,
            cert_name: None,
            ipv4: None,
            ipv6: None,
            stun_port: None,
        }
    }

    fn derp_only(node_byte: u8) -> DirectDevice {
        DirectDevice {
            address: "0.0.0.0:0".parse().unwrap(),
            fingerprint: String::new(),
            tailscale: Some(omt_common::models::TailscaleEndpoint {
                node_key: format!("nodekey:{}", format!("{node_byte:02x}").repeat(32)),
                derp_servers: vec![derp("https://derp.example")],
                tailscale_ip: None,
            }),
        }
    }

    #[test]
    fn direct_device_update_is_in_place_and_preserves_other_fields() {
        let mut reg = reg_with_default();
        let id = new_id(31);
        let fp = format!("SHA256:{}", "A".repeat(43));
        let initial = direct("127.0.0.1:4222", &fp);
        add_direct_profile(
            &mut reg,
            id.clone(),
            "Local",
            initial.clone(),
            StorageMode::WebviewPartition,
            10,
        )
        .unwrap();
        let before = find_profile(&reg, &id).unwrap().clone();
        let updated = direct("127.0.0.1:4223", &fp);
        update_direct_device(&mut reg, &id, &initial, updated.clone()).unwrap();
        let after = find_profile(&reg, &id).unwrap();
        assert_eq!(after.direct_device.as_ref(), Some(&updated));
        assert_eq!(after.id, before.id);
        assert_eq!(after.name, before.name);
        assert_eq!(after.color, before.color);
        assert_eq!(after.web_base_url, before.web_base_url);
        assert_eq!(after.storage_mode, before.storage_mode);
        assert_eq!(after.profile_rev, before.profile_rev);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(after.lifecycle_state, before.lifecycle_state);
        assert_eq!(reg.last_active_profile_id.as_deref(), Some(id.as_str()));
        assert_eq!(reg.default_profile_id.as_deref(), Some(DEFAULT_PROFILE_ID));
        validate_registry(&reg).unwrap();
    }

    #[test]
    fn direct_device_update_rejects_stale_expected_and_fingerprint_change() {
        let mut reg = reg_with_default();
        let id = new_id(32);
        let initial = direct("127.0.0.1:4222", "");
        add_direct_profile(
            &mut reg,
            id.clone(),
            "Local",
            initial.clone(),
            StorageMode::WebviewPartition,
            10,
        )
        .unwrap();
        let stale = direct("127.0.0.1:4223", "");
        let err = update_direct_device(
            &mut reg,
            &id,
            &stale,
            direct("127.0.0.1:4224", ""),
        )
        .unwrap_err();
        assert!(err.contains("changed since it was loaded"), "{err}");
        assert_eq!(
            find_profile(&reg, &id).unwrap().direct_device.as_ref(),
            Some(&initial)
        );

        let fp1 = "SHA256:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
        let fp2 = format!("SHA256:{}AQE", "AQEB".repeat(10));
        let mut reg = reg_with_default();
        let id = new_id(33);
        let pinned = direct("127.0.0.1:4222", fp1);
        add_direct_profile(
            &mut reg,
            id.clone(),
            "Pinned",
            pinned.clone(),
            StorageMode::WebviewPartition,
            11,
        )
        .unwrap();
        let err = update_direct_device(
            &mut reg,
            &id,
            &pinned,
            direct("127.0.0.1:4223", &fp2),
        )
        .unwrap_err();
        assert!(err.contains("fingerprint"), "{err}");
        assert_eq!(
            find_profile(&reg, &id).unwrap().direct_device.as_ref(),
            Some(&pinned)
        );
        // Same fingerprint with a new address is allowed.
        update_direct_device(
            &mut reg,
            &id,
            &pinned,
            direct("127.0.0.1:4223", fp1),
        )
        .unwrap();
    }

    #[test]
    fn direct_device_update_validates_endpoint_and_target_profile() {
        let mut reg = reg_with_default();
        let id = new_id(34);
        let initial = direct("127.0.0.1:4222", "");
        add_direct_profile(
            &mut reg,
            id.clone(),
            "Local",
            initial.clone(),
            StorageMode::WebviewPartition,
            12,
        )
        .unwrap();
        assert!(update_direct_device(
            &mut reg,
            &id,
            &initial,
            direct("0.0.0.0:0", ""),
        )
        .is_err());
        // The built-in default is a server profile, not a direct device.
        assert!(update_direct_device(
            &mut reg,
            DEFAULT_PROFILE_ID,
            &initial,
            direct("127.0.0.1:4223", ""),
        )
        .is_err());
        assert!(update_direct_device(
            &mut reg,
            &new_id(35),
            &initial,
            direct("127.0.0.1:4223", ""),
        )
        .is_err());
        // A deleting tombstone is not updatable.
        let deleting = new_id(36);
        add_direct_profile(
            &mut reg,
            deleting.clone(),
            "Gone",
            initial.clone(),
            StorageMode::WebviewPartition,
            13,
        )
        .unwrap();
        mark_deleting(&mut reg, &deleting).unwrap();
        assert!(update_direct_device(
            &mut reg,
            &deleting,
            &initial,
            direct("127.0.0.1:4224", ""),
        )
        .is_err());
    }

    #[test]
    fn direct_device_update_rejects_duplicate_address_but_allows_self() {
        let mut reg = reg_with_default();
        let a = new_id(41);
        let b = new_id(42);
        let device_a = direct("127.0.0.1:4222", "");
        let device_b = direct("127.0.0.1:4223", "");
        add_direct_profile(
            &mut reg,
            a.clone(),
            "A",
            device_a.clone(),
            StorageMode::WebviewPartition,
            20,
        )
        .unwrap();
        add_direct_profile(
            &mut reg,
            b.clone(),
            "B",
            device_b.clone(),
            StorageMode::WebviewPartition,
            21,
        )
        .unwrap();
        // Re-saving the same profile's own address is not a duplicate.
        update_direct_device(&mut reg, &a, &device_a, device_a.clone()).unwrap();
        // Pointing A at B's address is rejected.
        let err = update_direct_device(&mut reg, &a, &device_a, device_b).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(
            find_profile(&reg, &a).unwrap().direct_device.as_ref(),
            Some(&device_a)
        );
    }

    #[test]
    fn direct_device_update_duplicate_check_handles_derp_only_endpoints() {
        let mut reg = reg_with_default();
        let a = new_id(43);
        let b = new_id(44);
        let a_device = derp_only(1);
        let b_device = derp_only(2);
        add_direct_profile(
            &mut reg,
            a.clone(),
            "A",
            a_device.clone(),
            StorageMode::WebviewPartition,
            22,
        )
        .unwrap();
        add_direct_profile(
            &mut reg,
            b.clone(),
            "B",
            b_device.clone(),
            StorageMode::WebviewPartition,
            23,
        )
        .unwrap();
        let mut changed = a_device.clone();
        changed.tailscale.as_mut().unwrap().derp_servers = vec![derp("txt://stun.example")];
        update_direct_device(&mut reg, &a, &a_device, changed.clone()).unwrap();
        let err = update_direct_device(&mut reg, &a, &changed, derp_only(3)).unwrap_err();
        assert!(err.contains("identity"), "{err}");
        // Reusing another DERP-only device's node key is rejected even though
        // the address field matches the placeholder.
        let err = update_direct_device(&mut reg, &b, &b_device, derp_only(1)).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
    }
}
