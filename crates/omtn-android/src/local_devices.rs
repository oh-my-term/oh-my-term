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

#[tauri::command]
pub async fn local_direct_device_add(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
    endpoint: DirectDevice,
) -> Result<AccountDirectDevice, String> {
    require_local_device_page(&window)?;
    endpoint.validate()?;
    let trimmed = name.trim().to_owned();
    if trimmed.is_empty()
        || trimmed.chars().count() > 128
        || trimmed.chars().any(char::is_control)
    {
        return Err("invalid device name".into());
    }
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let fp_display = if endpoint.fingerprint.is_empty() {
        if zh {
            "首次连接时确认 (TOFU)"
        } else {
            "Confirm on first connect (TOFU)"
        }
    } else {
        endpoint.fingerprint.as_str()
    };
    let mut addr_parts = Vec::new();
    if endpoint.has_direct_address() {
        addr_parts.push(endpoint.address.to_string());
    }
    if let Some(ts) = &endpoint.tailscale {
        let relays: Vec<String> = ts
            .derp_servers
            .iter()
            .map(|s| {
                let tls = if s.url.starts_with("http://") {
                    if zh { "明文 HTTP" } else { "plaintext HTTP" }
                } else if s.cert_sha256.is_some() {
                    if zh { "IP-DERP 证书固定" } else { "IP-DERP cert-pinned" }
                } else if s.ip_derp {
                    if zh { "IP-DERP 无证书校验" } else { "IP-DERP unverified TLS" }
                } else if zh {
                    "HTTPS CA 校验"
                } else {
                    "HTTPS CA"
                };
                format!("{} ({tls})", s.url)
            })
            .collect();
        addr_parts.push(format!("DERP [{}]: {}", ts.node_key, relays.join(", ")));
    }
    let addr_display = addr_parts.join(" + ");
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
            let duplicate = if endpoint.has_direct_address() {
                devices.iter().any(|item| {
                    item.direct_endpoint.has_direct_address()
                        && item.direct_endpoint.address == endpoint.address
                })
            } else if let Some(ts) = &endpoint.tailscale {
                let target_key = ts.canonical_node_key_hex();
                devices.iter().any(|item| {
                    !item.direct_endpoint.has_direct_address()
                        && item
                            .direct_endpoint
                            .tailscale
                            .as_ref()
                            .is_some_and(|other| other.canonical_node_key_hex() == target_key)
                })
            } else {
                false
            };
            if duplicate {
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
