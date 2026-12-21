//! Identity selection and the path-free IPC view used by both shells.
//! Each shell still owns its command parameters, empty-registry fallback,
//! storage, confirmation and unlock state.

use super::{KeyRefParams, TargetKey, EMPTY_REGISTRY_TARGET};
use crate::identity_registry::{self as registry, IdentityKeyEntry, RegistryStore};
use serde::Serialize;
use serde_json::{json, Map, Value};

/// A legacy page must not silently use the default when a device override
/// exists. New global operations opt in explicitly. Device operations must
/// match the binding version and, when supplied, the full key id.
pub fn resolve_target_with(
    store: &RegistryStore,
    key_ref: Option<&KeyRefParams>,
) -> Result<TargetKey, String> {
    let Some(key_ref) = key_ref else {
        if !store.bindings.is_empty() {
            return Err(
                "identity_context_required: this page has no device context while a per-device key binding exists — update the app page to continue"
                    .to_string(),
            );
        }
        return resolve_implicit_target(store);
    };
    if key_ref.global {
        return resolve_implicit_target(store);
    }

    // An empty lookup could silently miss a device override. Check without
    // trimming the actual lookup key.
    let scope = key_ref
        .scope
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or("invalid keyRef: scope missing")?;
    let device = key_ref
        .device_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or("invalid keyRef: deviceId missing")?;
    let key_id = registry::validate_snapshot(
        store,
        scope,
        device,
        key_ref.key_id.as_deref(),
        key_ref.binding_version.unwrap_or(0),
    )?;
    if key_id.is_empty() {
        return Ok(EMPTY_REGISTRY_TARGET);
    }
    registered_target(store, &key_id)
}

fn registered_target(store: &RegistryStore, key_id: &str) -> Result<TargetKey, String> {
    store
        .keys
        .iter()
        .find(|key| key.key_id == key_id)
        .cloned()
        .map(TargetKey::Registered)
        .ok_or_else(|| "identity_key_not_found".to_string())
}

/// Also used for read-only descriptions that may name the implicit key
/// even when the legacy signing guard above would refuse to use it.
pub(super) fn resolve_implicit_target(store: &RegistryStore) -> Result<TargetKey, String> {
    if let Some(default) = &store.default_key_id {
        return registered_target(store, default);
    }
    match store.keys.as_slice() {
        [single] => Ok(TargetKey::Registered(single.clone())),
        [] => Ok(EMPTY_REGISTRY_TARGET),
        _ => Err("identity registry invariant violated: multiple keys with no default".to_string()),
    }
}

/// A profile's registry as seen by omta. Never serialize IdentityKeyEntry
/// directly. It may contain a private file path.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryKeyView {
    pub key_id: String,
    pub pubkey_ssh: String,
    pub comment: String,
    pub created_at: u64,
    pub source: String,
    pub encrypted: bool,
    pub unlocked: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryBindingView {
    pub key_id: String,
    pub binding_version: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryView {
    pub keys: Vec<RegistryKeyView>,
    pub default_key_id: Option<String>,
    pub bindings: Map<String, Value>,
    pub default_version: u64,
    /// Counters survive binding removal. A follower uses the larger of
    /// defaultVersion and its own counter to reconstruct a valid snapshot.
    pub device_versions: Map<String, Value>,
}

/// Desktop may have an "auto" detection marker. Mobile always has an
/// explicit keystore file and reports encryption from its container header.
pub(super) struct KeyStatus {
    pub source: &'static str,
    pub encrypted: bool,
    pub unlocked: bool,
}

fn entry_comment(stored: &str, fallback: impl FnOnce() -> Option<String>) -> String {
    if stored.trim().is_empty() {
        fallback().unwrap_or_default()
    } else {
        stored.to_string()
    }
}

pub(super) fn registry_view(
    store: &RegistryStore,
    status: impl Fn(&IdentityKeyEntry) -> KeyStatus,
) -> RegistryView {
    let keys = store
        .keys
        .iter()
        .map(|entry| {
            let state = status(entry);
            RegistryKeyView {
                key_id: entry.key_id.clone(),
                pubkey_ssh: entry.pubkey_ssh.clone(),
                comment: entry_comment(
                    &entry.comment,
                    crate::omtn_device_name::device_display_name,
                ),
                created_at: entry.created_at,
                source: state.source.to_string(),
                encrypted: state.encrypted,
                unlocked: state.unlocked,
            }
        })
        .collect();
    let mut bindings = Map::new();
    for (scope, devices) in &store.bindings {
        let mut view = Map::new();
        if let Some(devices) = devices.as_object() {
            for (device, entry) in devices {
                let binding = RegistryBindingView {
                    key_id: entry["key_id"].as_str().unwrap_or_default().to_string(),
                    binding_version: entry["binding_version"].as_u64().unwrap_or(0),
                };
                view.insert(device.clone(), json!(binding));
            }
        }
        bindings.insert(scope.clone(), Value::Object(view));
    }

    let mut device_versions = Map::new();
    for (key, version) in &store.binding_versions {
        if let Some((scope, device)) = key.split_once('\0') {
            let devices = device_versions
                .entry(scope)
                .or_insert_with(|| Value::Object(Map::new()));
            devices[device] = Value::from(version.as_u64().unwrap_or(0));
        }
    }
    RegistryView {
        keys,
        default_key_id: store.default_key_id.clone(),
        bindings,
        default_version: store.default_version,
        device_versions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_comment_falls_back_to_device_name_only_when_nameless() {
        assert_eq!(
            entry_comment("named", || panic!("unneeded lookup")),
            "named"
        );
        assert_eq!(entry_comment(" \t ", || Some("device".into())), "device");
        assert_eq!(entry_comment("", || None), "");
    }
}
