//! Global proxy configuration (#3 三档) — android leg. The MECHANISM is
//! shared (crates/proxy_tunnels.rs: parsing, tunnels, env semantics);
//! POLICY — which mode a device uses — is omta's.
//!
//! Host builds have no KV store: the pure resolution helpers compile (and
//! are pinned by host tests, the `test` cfg below mirrors lib.rs's
//! effective_manifest_url pattern) while the storage-backed readers/writers
//! and the two commands exist only on mobile targets.

// comment #622 下沉：唯一实现在 omt-common（omtc 公开仓同样引用）。
// 本仓经 workspace git-tag 依赖；tag 未发前由根 Cargo.toml 的 [patch]
// 指向兄弟 checkout 联调，发车时 bump tag 并撤 patch。
pub use omt_common::proxy_tunnels;

use self::proxy_tunnels::ProxyMode;

/// The stored (mode, url), defaulting like every pre-config shell: system
/// with an empty URL = today's behavior (tokio-tungstenite never read env
/// proxies, so system-with-no-env IS direct). On host builds there is no
/// store — the default is the answer.
pub fn read_proxy_config() -> (String, String) {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return read_stored();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    (ProxyMode::System.to_value(), String::new())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn read_stored() -> (String, String) {
    let mode = crate::storage::get_secret("proxy_mode")
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| ProxyMode::parse(&s).map(|m| m.to_value()))
        .unwrap_or_else(|| ProxyMode::System.to_value());
    let url = crate::storage::get_secret("proxy_url")
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    (mode, url)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn write_stored(mode: &str, url: &str) -> Result<(), String> {
    crate::storage::set_secret("proxy_mode", mode.as_bytes()).map_err(|e| e.to_string())?;
    crate::storage::set_secret("proxy_url", url.as_bytes()).map_err(|e| e.to_string())
}

/// host:port of the saved omts base — the target `egress_active` answers
/// against. Pure (raw value in) so host tests pin it without the store.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn server_endpoint_from(raw: Option<&[u8]>) -> (String, u16) {
    let saved = raw.and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("");
    if let Ok(uri) = saved.parse::<tokio_tungstenite::tungstenite::http::Uri>() {
        // Require a web scheme — http::Uri happily parses "junk" as an
        // authority-form URI and would answer ("junk", 80).
        if matches!(uri.scheme_str(), Some("http" | "https" | "ws" | "wss")) {
            if let Some(host) = uri.host() {
                let default_port = if matches!(uri.scheme_str(), Some("https" | "wss")) {
                    443
                } else {
                    80
                };
                return (host.to_string(), uri.port_u16().unwrap_or(default_port));
            }
        }
    }
    ("omts.invalid".to_string(), 443)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn view(mode: String, url: String) -> self::proxy_tunnels::ProxyConfigView {
    let raw = crate::storage::get_secret(crate::WEB_BASE_URL_KEY)
        .ok()
        .flatten();
    let (host, port) = server_endpoint_from(raw.as_deref());
    self::proxy_tunnels::ProxyConfigView {
        egress_active: self::proxy_tunnels::egress_active(&mode, &url, &host, port),
        mode,
        url,
        // mac/android/ios follow the OS for the WebView leg (#3 §0a-5)
        webview_policy: "system",
        restart_required: false,
        // issue #16 W9-04 (r2): the mobile shells store the proxy URL in
        // the system keystore (storage::set_secret), so the page may say
        // the address survives a restart. The desktop shell reports
        // "memory"; shells without the field get the page's neutral wording.
        credential_storage: Some("platform"),
        // The URL in the keystore is what the user entered; the mobile shell
        // has no plaintext-migration refusal state (r3-h desktop-only bit).
        needs_reentry: false,
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
pub fn proxy_config_get() -> Result<self::proxy_tunnels::ProxyConfigView, String> {
    let (mode, url) = read_stored();
    Ok(view(mode, url))
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
pub fn proxy_config_set(
    mode: String,
    url: String,
) -> Result<self::proxy_tunnels::ProxyConfigView, String> {
    let (mode, url) = self::proxy_tunnels::validate_proxy_set(&mode, &url)?;
    write_stored(&mode, &url)?;
    Ok(view(mode, url))
}

/// The updater leg's egress decision from the stored global config (#3 §4),
/// resolved FRESH at each check (same contract as the desktop leg). An
/// invalid custom URL passes THROUGH — the fetch errors on it instead of
/// silently falling back to direct.
pub fn egress_for_updater() -> omta_updater::http::EgressProxy {
    let (mode, url) = read_proxy_config();
    match ProxyMode::parse(&mode) {
        Some(ProxyMode::None) => omta_updater::http::EgressProxy::Direct,
        Some(ProxyMode::Custom) => omta_updater::http::EgressProxy::Custom(url),
        _ => omta_updater::http::EgressProxy::System,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_endpoint_parses_saved_base() {
        assert_eq!(
            server_endpoint_from(Some(b"https://omts.example.com/omt/")),
            ("omts.example.com".to_string(), 443)
        );
        assert_eq!(
            server_endpoint_from(Some(b"http://h.example:8080/")),
            ("h.example".to_string(), 8080)
        );
        // no onboarding yet / junk → neutral fallback
        assert_eq!(
            server_endpoint_from(None),
            ("omts.invalid".to_string(), 443)
        );
        assert_eq!(
            server_endpoint_from(Some(b"junk")),
            ("omts.invalid".to_string(), 443)
        );
    }

    #[test]
    fn host_read_is_the_preconfig_default() {
        assert_eq!(read_proxy_config(), ("system".to_string(), String::new()));
    }
}
