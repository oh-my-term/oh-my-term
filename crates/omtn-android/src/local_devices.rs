use crate::omtn_direct::format_endpoint_display;
use omt_common::models::{AccountDirectDevice, DirectDevice};

#[cfg(any(target_os = "android", target_os = "ios"))]
const STORAGE_KEY: &str = "local_direct_devices";

#[cfg(any(target_os = "android", target_os = "ios"))]
static DIRECTORY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn load() -> Result<Vec<AccountDirectDevice>, String> {
    let Some(data) = crate::storage::get_secret(STORAGE_KEY).map_err(|e| e.to_string())? else {
        return Ok(Vec::new());
    };
    serde_json::from_slice(&data).map_err(|e| format!("reading local direct devices: {e}"))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn load() -> Result<Vec<AccountDirectDevice>, String> {
    Ok(Vec::new())
}

#[tauri::command]
pub fn local_direct_device_list() -> Result<Vec<AccountDirectDevice>, String> {
    load()
}

fn require_local_device_page(window: &tauri::WebviewWindow) -> Result<(), String> {
    let url = window.url().map_err(|error| error.to_string())?;
    let path = url
        .as_str()
        .split_once('?')
        .map_or(url.as_str(), |(base, _)| base);
    let origin = crate::local_omta_origin();
    let allowed = path == format!("{origin}/onboarding.html")
        || path == format!("{origin}/terminal.html");
    if window.label() != "main" || !allowed {
        return Err("local direct devices can only be changed from the main workspace".into());
    }
    Ok(())
}

fn validate_device_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim().to_owned();
    if trimmed.is_empty()
        || trimmed.chars().count() > 128
        || trimmed.chars().any(char::is_control)
    {
        return Err("invalid device name".into());
    }
    Ok(trimmed)
}

fn format_fingerprint(fingerprint: &str, zh: bool) -> String {
    if fingerprint.is_empty() {
        if zh {
            "首次连接时确认 (TOFU)".to_string()
        } else {
            "Confirm on first connect (TOFU)".to_string()
        }
    } else {
        fingerprint.to_string()
    }
}

fn endpoint_conflicts(
    devices: &[AccountDirectDevice],
    endpoint: &DirectDevice,
    skip_id: Option<&str>,
) -> bool {
    let others = || {
        devices
            .iter()
            .filter(move |item| skip_id.is_none_or(|id| item.id != id))
    };
    if endpoint.has_direct_address() {
        others().any(|item| {
            item.direct_endpoint.has_direct_address()
                && item.direct_endpoint.address == endpoint.address
        })
    } else if let Some(ts) = &endpoint.tailscale {
        let target_key = ts.canonical_node_key_hex();
        others().any(|item| {
            !item.direct_endpoint.has_direct_address()
                && item
                    .direct_endpoint
                    .tailscale
                    .as_ref()
                    .is_some_and(|other| other.canonical_node_key_hex() == target_key)
        })
    } else {
        false
    }
}

/// Validate an update against the current directory snapshot and return the
/// index of the target device. Used both before showing the confirmation
/// dialog and again under the directory lock when applying it, so any drift
/// (including a fingerprint change) is rejected.
fn check_update(
    devices: &[AccountDirectDevice],
    id: &str,
    expected: &DirectDevice,
    endpoint: &DirectDevice,
) -> Result<usize, String> {
    expected.validate()?;
    endpoint.validate()?;
    if expected.fingerprint != endpoint.fingerprint {
        return Err("device fingerprint cannot be changed".into());
    }
    let index = devices
        .iter()
        .position(|item| item.id == id)
        .ok_or_else(|| "local direct device not found".to_string())?;
    if devices[index].direct_endpoint != *expected {
        return Err("local direct device changed; reload and try again".into());
    }
    if endpoint_conflicts(devices, endpoint, Some(id)) {
        return Err("device endpoint already exists in the local device list".into());
    }
    if expected.device_id() != endpoint.device_id() {
        return Err("cannot change direct device identity".into());
    }
    Ok(index)
}

#[tauri::command]
pub async fn local_direct_device_add(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
    endpoint: DirectDevice,
) -> Result<AccountDirectDevice, String> {
    require_local_device_page(&window)?;
    endpoint.validate()?;
    let trimmed = validate_device_name(&name)?;
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let fp_display = format_fingerprint(&endpoint.fingerprint, zh);
    let addr_display = format_endpoint_display(&endpoint, zh);
    let msg = if zh {
        format!(
            "允许添加本机直连设备？\n\n名称：{}\n地址：{}\n指纹：{}",
            trimmed, addr_display, fp_display
        )
    } else {
        format!(
            "Add this local direct device?\n\nName: {}\nAddress: {}\nFingerprint: {}",
            trimmed, addr_display, fp_display
        )
    };
    let cfg = if zh {
        crate::confirm_dialog::DialogConfirm::zh("添加直连设备", msg)
    } else {
        crate::confirm_dialog::DialogConfirm::en("Add direct device", msg)
    };
    if !crate::confirm_dialog::confirm(&app, cfg).await? {
        return Err("cancelled by user".into());
    }
    tokio::task::spawn_blocking(move || {
        update_directory(|devices| {
            use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

            if devices.len() >= 32 {
                return Err("local device list is full".into());
            }
            if endpoint_conflicts(devices, &endpoint, None) {
                return Err("device endpoint already exists in the local device list".into());
            }
            let mut nonce = [0u8; 12];
            getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
            let item = AccountDirectDevice {
                id: format!("local_{}", URL_SAFE_NO_PAD.encode(nonce)),
                name: trimmed,
                direct_endpoint: endpoint,
            };
            devices.push(item.clone());
            Ok(item)
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn local_direct_device_update(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    id: String,
    expected: DirectDevice,
    endpoint: DirectDevice,
) -> Result<(), String> {
    require_local_device_page(&window)?;
    let id_check = id.clone();
    let expected_check = expected.clone();
    let endpoint_check = endpoint.clone();
    let name = tokio::task::spawn_blocking(move || {
        let devices = load()?;
        let index = check_update(&devices, &id_check, &expected_check, &endpoint_check)?;
        Ok::<_, String>(devices[index].name.clone())
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let fp_display = format_fingerprint(&endpoint.fingerprint, zh);
    let old_display = format_endpoint_display(&expected, zh);
    let new_display = format_endpoint_display(&endpoint, zh);
    let msg = if zh {
        format!(
            "允许更新本机直连设备？\n\n名称：{}\n原地址：{}\n新地址：{}\n指纹：{}",
            name, old_display, new_display, fp_display
        )
    } else {
        format!(
            "Update this local direct device?\n\nName: {}\nOld address: {}\nNew address: {}\nFingerprint: {}",
            name, old_display, new_display, fp_display
        )
    };
    let cfg = if zh {
        crate::confirm_dialog::DialogConfirm::zh("更新直连设备", msg)
    } else {
        crate::confirm_dialog::DialogConfirm::en("Update direct device", msg)
    };
    if !crate::confirm_dialog::confirm(&app, cfg).await? {
        return Err("cancelled by user".into());
    }
    // Serialize the write with opens that read the saved endpoint.
    let _admission = crate::connections::LOCAL_CONNECTION_ADMISSION.lock().await;
    tokio::task::spawn_blocking(move || {
        update_directory(|devices| {
            let index = check_update(devices, &id, &expected, &endpoint)?;
            devices[index].direct_endpoint = endpoint;
            Ok(())
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(())
}

#[tauri::command]
pub async fn local_direct_device_probe(
    window: tauri::WebviewWindow,
    host: String,
) -> Result<Option<String>, String> {
    require_local_device_page(&window)?;
    Ok(crate::omtn_direct::probe_direct_device_port(&host)
        .await?
        .map(|addr| addr.to_string()))
}

#[tauri::command]
pub async fn tailscale_probe_derp(
    window: tauri::WebviewWindow,
    spec: omt_common::models::DerpServerSpec,
) -> Result<omt_p2p::derp::DerpProbeResult, String> {
    require_local_device_page(&window)?;
    spec.validate()?;
    Ok(omt_p2p::derp::probe_derp_server(&spec).await)
}

#[tauri::command]
pub fn tailscale_parse_derp_map(
    window: tauri::WebviewWindow,
    raw: String,
) -> Result<Vec<omt_common::models::DerpServerSpec>, String> {
    require_local_device_page(&window)?;
    if raw.len() > 256 * 1024 {
        return Err("derpMap JSON exceeds 256 KiB limit".into());
    }
    omt_common::models::parse_tailscale_derp_map(&raw)
}

#[tauri::command]
pub async fn tailscale_local_peers(
    window: tauri::WebviewWindow,
) -> Result<Vec<omt_p2p::tailscale::LocalTailscalePeer>, String> {
    require_local_device_page(&window)?;
    Ok(omt_p2p::tailscale::discover_local_tailscale_peers().await)
}

#[tauri::command]
pub async fn local_direct_device_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    id: String,
) -> Result<(), String> {
    require_local_device_page(&window)?;
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        crate::confirm_dialog::DialogConfirm::zh(
            "移除直连设备",
            "确定从本机移除该直连设备并断开相关连接？".to_string(),
        )
    } else {
        crate::confirm_dialog::DialogConfirm::en(
            "Remove direct device",
            "Remove this local direct device and close its active connections?".to_string(),
        )
    };
    if !crate::confirm_dialog::confirm(&app, cfg).await? {
        return Err("cancelled by user".into());
    }
    let _admission = crate::connections::LOCAL_CONNECTION_ADMISSION.lock().await;
    let id_for_remove = id.clone();
    tokio::task::spawn_blocking(move || {
        update_directory(|devices| {
            devices.retain(|item| item.id != id_for_remove);
            Ok(())
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    crate::connections::close_connections_for_scope(&id);
    Ok(())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn update_directory<T>(
    change: impl FnOnce(&mut Vec<AccountDirectDevice>) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = DIRECTORY_LOCK.lock().map_err(|e| e.to_string())?;
    let mut devices = load()?;
    let value = change(&mut devices)?;
    let data = serde_json::to_vec(&devices).map_err(|e| e.to_string())?;
    crate::storage::set_secret(STORAGE_KEY, &data).map_err(|e| e.to_string())?;
    Ok(value)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn update_directory<T>(
    _change: impl FnOnce(&mut Vec<AccountDirectDevice>) -> Result<T, String>,
) -> Result<T, String> {
    Err("local device storage is only available on mobile".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use omt_common::models::{DerpServerSpec, TailscaleEndpoint};

    fn endpoint(addr: &str, fingerprint: &str) -> DirectDevice {
        DirectDevice {
            address: addr.parse().unwrap(),
            fingerprint: fingerprint.to_string(),
            tailscale: None,
        }
    }

    fn tailscale_endpoint(node_key: &str) -> TailscaleEndpoint {
        TailscaleEndpoint {
            node_key: format!("nodekey:{node_key}"),
            derp_servers: vec![DerpServerSpec::default_public()],
            tailscale_ip: None,
        }
    }

    fn device(id: &str, name: &str, ep: DirectDevice) -> AccountDirectDevice {
        AccountDirectDevice {
            id: id.to_string(),
            name: name.to_string(),
            direct_endpoint: ep,
        }
    }

    #[test]
    fn update_in_place_preserves_id_name_and_other_devices() {
        let fp = format!("SHA256:{}", "A".repeat(43));
        let old = endpoint("10.0.0.1:8765", &fp);
        let other = device("local_other", "other", endpoint("10.0.0.9:8765", ""));
        let mut devices = vec![device("local_a", "desk", old.clone()), other.clone()];
        let new = endpoint("10.0.0.2:8765", &fp);
        let index = check_update(&devices, "local_a", &old, &new).unwrap();
        devices[index].direct_endpoint = new.clone();
        assert_eq!(devices[0].id, "local_a");
        assert_eq!(devices[0].name, "desk");
        assert_eq!(devices[0].direct_endpoint, new);
        assert_eq!(devices[1].id, other.id);
        assert_eq!(devices[1].name, other.name);
        assert_eq!(devices[1].direct_endpoint, other.direct_endpoint);
    }

    #[test]
    fn update_rejects_tofu_identity_change() {
        let old = endpoint("10.0.0.1:8765", "");
        let devices = vec![device("local_a", "desk", old.clone())];
        let new = endpoint("10.0.0.2:8765", "");
        assert!(check_update(&devices, "local_a", &old, &new).unwrap_err().contains("identity"));
    }

    #[test]
    fn update_rejects_stale_expected() {
        let old = endpoint("10.0.0.1:8765", "");
        let devices = vec![device("local_a", "desk", endpoint("10.0.0.3:8765", ""))];
        let err = check_update(&devices, "local_a", &old, &endpoint("10.0.0.2:8765", "")).unwrap_err();
        assert!(err.contains("changed"));
    }

    #[test]
    fn update_rejects_fingerprint_change() {
        let fp_a = format!("SHA256:{}", "A".repeat(43));
        let fp_b = format!("SHA256:{}Q", "A".repeat(42));
        let old = endpoint("10.0.0.1:8765", &fp_a);
        let devices = vec![device("local_a", "desk", old.clone())];
        let err = check_update(
            &devices,
            "local_a",
            &old,
            &endpoint("10.0.0.2:8765", &fp_b),
        )
        .unwrap_err();
        assert_eq!(err, "device fingerprint cannot be changed");
    }

    #[test]
    fn update_rejects_unknown_id() {
        let old = endpoint("10.0.0.1:8765", "");
        let devices = vec![device("local_a", "desk", old.clone())];
        let err = check_update(&devices, "local_missing", &old, &old).unwrap_err();
        assert!(err.contains("not found"));
    }

    #[test]
    fn update_rejects_duplicate_direct_address_of_other_device() {
        let old = endpoint("10.0.0.1:8765", "");
        let devices = vec![
            device("local_a", "desk", old.clone()),
            device("local_b", "laptop", endpoint("10.0.0.2:8765", "")),
        ];
        let err = check_update(&devices, "local_a", &old, &endpoint("10.0.0.2:8765", "")).unwrap_err();
        assert!(err.contains("already exists"));
    }

    #[test]
    fn update_rejects_duplicate_tailscale_node_key_of_other_device() {
        let key_a = "a".repeat(64);
        let key_b = "b".repeat(64);
        let old = DirectDevice {
            address: "0.0.0.0:0".parse().unwrap(),
            fingerprint: String::new(),
            tailscale: Some(tailscale_endpoint(&key_a)),
        };
        let devices = vec![
            device("local_a", "desk", old.clone()),
            device(
                "local_b",
                "laptop",
                DirectDevice {
                    address: "0.0.0.0:0".parse().unwrap(),
                    fingerprint: String::new(),
                    tailscale: Some(tailscale_endpoint(&key_b)),
                },
            ),
        ];
        let new = DirectDevice {
            address: "0.0.0.0:0".parse().unwrap(),
            fingerprint: String::new(),
            tailscale: Some(tailscale_endpoint(&key_b)),
        };
        let err = check_update(&devices, "local_a", &old, &new).unwrap_err();
        assert!(err.contains("already exists"));
    }

    #[test]
    fn update_allows_same_endpoint_for_same_device() {
        let old = endpoint("10.0.0.1:8765", "");
        let devices = vec![device("local_a", "desk", old.clone())];
        assert_eq!(check_update(&devices, "local_a", &old, &old).unwrap(), 0);
    }

    #[test]
    fn update_confirmation_display_includes_relay_security() {
        let mut ts = tailscale_endpoint(&"c".repeat(64));
        ts.derp_servers = vec![
            DerpServerSpec {
                url: "http://plain.example".to_string(),
                ..DerpServerSpec::default_public()
            },
            DerpServerSpec {
                url: "https://pinned.example".to_string(),
                ip_derp: true,
                cert_sha256: Some("SHA256:pin".to_string()),
                ..DerpServerSpec::default_public()
            },
            DerpServerSpec {
                url: "https://unverified.example".to_string(),
                ip_derp: true,
                ..DerpServerSpec::default_public()
            },
            DerpServerSpec {
                url: "https://ca.example".to_string(),
                ..DerpServerSpec::default_public()
            },
        ];
        let ep = DirectDevice {
            address: "0.0.0.0:0".parse().unwrap(),
            fingerprint: String::new(),
            tailscale: Some(ts),
        };
        let zh = format_endpoint_display(&ep, true);
        assert!(zh.contains("明文 HTTP"));
        assert!(zh.contains("IP-DERP 证书固定"));
        assert!(zh.contains("IP-DERP 无证书校验"));
        assert!(zh.contains("HTTPS CA 校验"));
        assert!(zh.contains(&format!("DERP [nodekey:{}]", "c".repeat(64))));
        let en = format_endpoint_display(&ep, false);
        assert!(en.contains("plaintext HTTP"));
        assert!(en.contains("IP-DERP cert-pinned"));
        assert!(en.contains("IP-DERP unverified TLS"));
        assert!(en.contains("HTTPS CA"));
    }
}
