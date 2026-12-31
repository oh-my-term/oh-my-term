use url::Url;

/// omt agent capability bits (agent-harness contract §5.4). omta
/// feature-detects per bit — no OMTN_CONTRACT bump. The struct shape must
/// stay IDENTICAL across omtn-desktop and omtn-android: both ShellInfo
/// structs serialize into `window.__OMT_SHELL__.agent` and omta reads the
/// same fields from either shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct AgentCaps {
    /// `agent_secret_set` / `agent_secret_remove` / `agent_secret_list`.
    pub secrets: bool,
    /// `agent_http_fetch` (the native HTTP egress with origin pinning).
    pub http: bool,
    /// `agent_http_cancel` (native cancellation of an in-flight HTTP fetch).
    pub http_cancel: bool,
    /// `agent_fs_*` (sandboxed filesystem grants, §5.2).
    pub fs: bool,
    /// `agent_mcp_*` (registry-driven MCP processes, §5.3).
    pub mcp: bool,
    /// `agent_local_bash` (local shell execution on direct desktop builds).
    pub bash: bool,
}

/// The window's own omts profile, as exposed to omta (issue #18). Deliberately
/// only the current profile — the cross-profile list lives behind the native
/// switcher window, never in the business page.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ShellProfileInfo {
    pub id: String,
    pub name: String,
    pub color: String,
    /// Canonical `host[:port]` of the profile's API root (no scheme/path).
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct: Option<ShellDirectDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ShellDirectDevice {
    pub ws_url: String,
    pub device_id: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<omt_common::models::TailscaleEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ShellInfo {
    pub contract_version: u32,
    pub omtn_version: String,
    pub platform: String,
    pub mobile_shell: bool,
    pub desktop_shell: bool,
    pub workspace_first: bool,
    pub remote_debug_direct: bool,
    pub local_omtc_setup: bool,
    pub split_view: bool,
    pub split_windows: bool,
    pub split_window_restore: bool,
    pub agent_window: bool,
    pub local_assets: bool,
    pub soft_keyboard_capable: bool,
    pub ws_proxy_available: bool,
    /// Mirrors omtn-android's capability bit so omta reads one shape on all
    /// shells; desktop ws_proxy has always allowed per-device multiplexing.
    pub ws_device_mux: bool,
    pub shared_device_mux: bool,
    pub tailscale_derp: bool,
    pub account_direct_devices: bool,
    pub native_shortcut_bridge: bool,
    /// `set_global_shortcut` (OS-global show/hide hotkey). Desktop only —
    /// mobile has no global hotkey concept. omta feature-detects and hides
    /// the setting when absent; no OMTN_CONTRACT bump (same pattern as the
    /// AgentCaps bits).
    pub global_shortcut: bool,
    /// #208 P2P data plane driver commands (`p2p_start` / `p2p_signal_in` /
    /// `p2p_send` / `p2p_close`). omta feature-detects and silently keeps
    /// the WS relay when absent; no OMTN_CONTRACT bump (same pattern as
    /// `ws_proxy_available` — optional capability with a fallback).
    pub p2p: bool,
    /// `open_oauth_session` — mobile-only OAuth consent surface with
    /// automatic return. Desktop sign-in runs inside the app webview, so
    /// there is no external sheet to dismiss; always false here. Mirrors
    /// omtn-android's field so omta reads one shape from either shell;
    /// omta feature-detects.
    pub oauth_session: bool,
    /// OAuth handback — mobile-only (issue #16 W1-01 step 2): the shell
    /// hands a system-browser `{ code, state }` back to the page. Desktop
    /// sign-in runs inside the app webview, so there is nothing to hand
    /// back; always false here. Mirrors omtn-android's field so omta reads
    /// one shape from either shell.
    pub oauth_handoff: bool,
    /// `installer_download_start` accepts an `on_progress`
    /// [`tauri::ipc::Channel`]. Tauri v2 moved the JS event listener behind
    /// the (absent) event plugin, so the Channel argument is the ONLY way
    /// omta can observe download progress; the legacy event emit stays for
    /// completeness. omta feature-detects; no OMTN_CONTRACT bump (same
    /// pattern as the other capability bits).
    pub installer_channel: bool,
    /// `installer_download_save` without a save dialog — the Android APK
    /// pipeline commits straight into the system Downloads collection. Only
    /// set by omtn-android builds carrying the `apk-installer` feature (our
    /// omtd channel; a future Google Play build ships without it — store
    /// policy forbids self-update downloads). Always false on desktop.
    pub installer_apk: bool,
    /// `installer_download_reveal` — open the platform file manager on a
    /// saved artifact (explorer /select / `open -R` / xdg-open). Desktop
    /// only; omta shows the "open directory" action only when this is set.
    pub installer_reveal: bool,
    /// SSH install channel commands (`ssh_install_*` / `ssh_known_hosts_*`,
    /// gitea oh-my-term#5): the new-device wizard can push a verified omtc
    /// package to a target over SSH. Desktop only — mobile keeps false and
    /// omta falls back to the copy-paste command. No OMTN_CONTRACT bump
    /// (optional capability with a fallback, same pattern as the others).
    pub ssh_install: bool,
    /// SSH install channel REVISION (wizard v2): the probe carries no
    /// platform — the target OS/arch is detected on connect; probe→run
    /// credential reuse via wizard sessions; private-key file picking in
    /// the native credential window. omta gates its v2 wizard UI on
    /// `ssh_install && ssh_install_version >= 2`; an older omtn reports
    /// the field absent (0) and omta keeps hiding the SSH entry.
    /// Capability-bit pattern, no OMTN_CONTRACT bump.
    pub ssh_install_version: u32,
    /// Google Play Billing + the concurrent terminal-stream quota (issue
    /// #229). Desktop is the free funnel (#203): always false here — only
    /// the omtn-android Play store variant sets it. Mirrors omtn-android's
    /// field so omta reads one shape from either shell; omta
    /// feature-detects, no OMTN_CONTRACT bump.
    pub billing: bool,
    /// Files tab save bridge (oh-my-term#30) — the `save_file_*` commands
    /// are registered and placement into the user's Downloads directory is
    /// available. Always true on desktop; the Android arm sets the same bit
    /// (DownloadsSink placement), iOS keeps it false until it ships a
    /// placement. omta feature-detects, no OMTN_CONTRACT bump.
    pub files_save: bool,
    pub files_save_as: bool,
    /// `save_file_write` accepts Tauri v2 raw binary IPC payloads (zero Base64).
    /// Older shells omit this bit and omta falls back to legacy Base64 JSON.
    pub files_save_raw: bool,
    /// `save_file_exists` checks persisted download handles across restarts.
    pub files_save_exists: bool,
    /// omtn↔omtn peer transfer commands (`peer_*`, gitea #19). Desktop sets
    /// it; the omta page uses it to show the `peers` tab. Capability-bit
    /// pattern, no OMTN_CONTRACT bump.
    pub peer_transfer: bool,
    pub peer_local: bool,
    /// Built-in ephemeral local shell + SSH client — mobile only (desktop users
    /// have native OS terminals / local omtc). Mirrors omtn-android's field.
    pub ephemeral_shell: bool,
    /// Native embedded Page Sessions (`page_session_*`, Tauri v2 child Webviews
    /// with isolated persistent storage and DOM/YOLO bridge). Desktop only.
    pub page_sessions: bool,
    /// `omtn_update_check_settings` / `omtn_update_check_set` /
    /// `omtn_update_check_now` — the shell's own update-check policy storage
    /// and signed-catalog probe behind the Sources & Updates omtn block
    /// (gitea#27). omta feature-detects the bit and hides the block on
    /// older shells and browser builds; no OMTN_CONTRACT bump (same pattern
    /// as the other capability bits). Mirrors omtn-android's field.
    pub omtn_update_check: bool,
    pub omtn_store_update_check: bool,
    pub app_store_managed: bool,
    /// Built-in official HTTPS mirrors (GitHub / Gitee / gh-proxy) can be
    /// probed and switched silently without a native confirmation dialog when
    /// the pinned signing key and HTTPS-only policy are unchanged.
    pub official_mirror_auto: bool,
    /// `mirror_update_channel_set` — atomic single-confirm mirror switch for
    /// omta + omtn (silent when keeping the exact same Ed25519 pin over HTTPS;
    /// one consolidated confirm window on pubkey change or HTTP downgrade).
    pub mirror_unified_apply: bool,
    /// Issue #18: the shell can host multiple isolated omts profiles. omta
    /// shows the Server/Profile entry only when this is true; older pages
    /// ignore the field.
    pub multi_profile: bool,
    pub admin_profile_picker: bool,
    /// Issue #18: the shell delivers sensitive app events by evaluating a
    /// dispatcher in the TARGET WebView only (`__omtDispatchNativeEvent`),
    /// and its init script bridges old `event.listen` calls into the same
    /// table. A page must use the local listener ONLY when this is true;
    /// older desktop shells lack the bit and still emit through Tauri.
    pub directed_events: bool,
    /// `proxy_config_get` reports `restart_required` for the CALLING window
    /// (issue #18 review). Older desktop shells always returned false from
    /// get/check, so omta keeps a pending restart note instead of clearing
    /// it when this bit is absent.
    pub proxy_restart_reporting: bool,
    /// The profile this window is bound to (null on native-only surfaces).
    pub profile: Option<ShellProfileInfo>,
    pub agent: AgentCaps,
}

/// gitea#27: the desktop startup self-update check defaults OFF (user call
/// 2026-09-19 — "保守起见，能用就不更新", opt-in only). Store-managed mobile
/// shells default ON instead (see omtn-android's counterpart); the check
/// there is notify-only because the store owns updates.
pub const DESKTOP_OMTN_STARTUP_CHECK_DEFAULT: bool = false;

/// Read the persisted startup-check flag from a desktop.json value. Absent
/// key = the conservative default above.
pub fn read_omtn_startup_check_from_value(cfg: &serde_json::Value) -> bool {
    cfg["omtn_startup_check_enabled"]
        .as_bool()
        .unwrap_or(DESKTOP_OMTN_STARTUP_CHECK_DEFAULT)
}

/// Write the startup-check flag into a desktop.json value (callers persist
/// through their usual read-modify-write under the config write lock).
pub fn write_omtn_startup_check_to_value(cfg: &mut serde_json::Value, enabled: bool) {
    cfg["omtn_startup_check_enabled"] = serde_json::Value::Bool(enabled);
}

// ---- omtn self-update channel (sources rewrite, gitea#27 follow-up) --------
//
// The desktop self-update channel is runtime-configurable: the signed
// catalog URL plus an optional pin key, stored next to the startup-check
// flag in desktop.json. Absent = the official GitHub catalog + the build's
// builtin release key (the compile-time behavior before the knob existed).
// The pin resolution is DELIBERATELY independent of the omta channel's pin
// (current_omta_update_config): omtn verifies the same key FAMILY but a
// mirror operator may pin each component separately — see
// effective_omtn_release_pin in main.rs (codex review Q2: no inheritance).

/// The official self-update catalog. Ships in the release-omtn component
/// repo — the repo every train publishes (PROJECT bumps even when omtc
/// does not). The catalog used to live only in release-omtc, whose
/// releases appear only when omtc itself changes: on omtc-less trains the
/// catalog went stale and installed shells reported "up to date" forever
/// (2026-09-20 catalog-stranding fix). Shells up to 4.2.5 keep reading
/// the old release-omtc default from their own builds.
pub const DEFAULT_OMTN_UPDATE_CATALOG_URL: &str =
    "https://github.com/oh-my-term/release-omtn/releases/latest/download/metainfo.json";

/// The configured catalog URL, or the official default when absent/blank.
pub fn omtn_update_catalog_url_from_value(cfg: &serde_json::Value) -> &str {
    match cfg["omtn_update_catalog_url"].as_str() {
        Some(value) if !value.trim().is_empty() => value,
        _ => DEFAULT_OMTN_UPDATE_CATALOG_URL,
    }
}

/// True when the effective channel is a CUSTOM (non-default) catalog —
/// the flag the settings view surfaces and check_now uses to pick the
/// download hint. Value-based, not storage-based: a stored copy of the
/// official URL reads as "default" (codex review P2#06 — a value-equality
/// reader and a presence-based one disagree after someone explicitly
/// saves the official URL, mislabeling it custom forever after).
pub fn omtn_update_catalog_url_configured_from_value(cfg: &serde_json::Value) -> bool {
    omtn_update_catalog_url_from_value(cfg) != DEFAULT_OMTN_UPDATE_CATALOG_URL
}

/// The configured omtn pin key (None = the build's builtin release key).
pub fn omtn_update_pubkey_from_value(cfg: &serde_json::Value) -> Option<&str> {
    cfg["omtn_update_pubkey_b64"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Patch the update-source fields into a desktop.json value. `None` leaves
/// the field untouched; `Some("")` clears it back to the default channel /
/// builtin key — the page only sends the empty string on an explicit
/// "reset" gesture (codex review Q9: an untouched input must be omitted,
/// else saving a URL change would silently wipe a stored pin).
pub fn write_omtn_update_source_to_value(
    cfg: &mut serde_json::Value,
    catalog_url: Option<&str>,
    pubkey_b64: Option<&str>,
) {
    let set_or_clear = |cfg: &mut serde_json::Value, key: &str, raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if let Some(obj) = cfg.as_object_mut() {
                obj.remove(key);
            }
        } else {
            cfg[key] = serde_json::Value::String(trimmed.to_string());
        }
    };
    if let Some(raw) = catalog_url {
        // Normalizing write: storing the official URL verbatim would make a
        // presence-based reader call it "custom" — canonicalize it back to
        // "field absent = default channel" (codex review P2#06).
        if raw.trim() == DEFAULT_OMTN_UPDATE_CATALOG_URL {
            if let Some(obj) = cfg.as_object_mut() {
                obj.remove("omtn_update_catalog_url");
            }
        } else {
            set_or_clear(cfg, "omtn_update_catalog_url", raw);
        }
    }
    if let Some(raw) = pubkey_b64 {
        set_or_clear(cfg, "omtn_update_pubkey_b64", raw);
    }
}

/// Normalize a submitted catalog URL. https-only (the fetch path enforces
/// the same policy via assert_url_allowed); credentials and fragments are
/// rejected the same way the omta channel's manifest URL is
/// (omtn_shell.rs's validate_update_config) — a catalog URL is machine
/// configuration, not a navigation target.
pub fn normalize_omtn_update_catalog_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("catalog URL is empty — send null to leave it, \"\" to reset".to_string());
    }
    let url = Url::parse(trimmed).map_err(|e| format!("invalid catalog URL: {e}"))?;
    if url.scheme() != "https" {
        return Err("catalog URL must use https://".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("catalog URL must not embed credentials".to_string());
    }
    if url.fragment().is_some() {
        return Err("catalog URL must not carry a fragment".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validate a submitted pin key: standard base64 of exactly 32 bytes
/// (Ed25519), returned as the canonical re-encoding plus its sha256
/// fingerprint — the same fingerprint shape the omta channel shows
/// (omtn_shell::validate_pubkey).
pub fn normalize_omtn_update_pubkey(raw: &str) -> Result<(String, String), String> {
    use base64::Engine as _;
    let trimmed = raw.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|_| "pinned public key must be standard base64".to_string())?;
    if bytes.len() != 32 {
        return Err("pinned public key must encode exactly 32 bytes".to_string());
    }
    let canonical = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let fingerprint = {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(&bytes);
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
        out
    };
    Ok((canonical, fingerprint))
}

pub fn normalize_web_base_url(raw: &str, allow_dev_http: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("web base URL is required".to_string());
    }

    let mut url = Url::parse(trimmed).map_err(|e| format!("invalid URL: {e}"))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_dev_http && is_allowed_dev_http_host(url.host_str()) => {}
        "http" => return Err("web base URL must use https://".to_string()),
        _ => return Err("web base URL must use https://".to_string()),
    }

    if !url.path().ends_with('/') {
        let next_path = format!("{}/", url.path());
        url.set_path(&next_path);
    }

    Ok(url.to_string())
}

/// Debug builds only: the hosts a plain `http://` server root may point at.
/// True loopback only (codex round 3). `10.0.2.2` — the Android emulator's
/// alias for its host — is a mobile-only exception (omtn-android keeps it):
/// on a desktop it is an ordinary routable address, and the same rule now
/// also governs where an SSH install may send its setup token in clear.
fn is_allowed_dev_http_host(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1"))
}

/// P2P kill switch (#208 §5): `OMT_DISABLE_P2P=1` (or `true`/`yes`) takes
/// the shell capability bit dark, so EVERY omta — old or new, no OTA
/// needed — sees P2P unavailable and stays on the WS relay. omtc honors the
/// same variable for the device side. Mobile shells have no launch-env
/// mechanism; there the omta settings toggle is the opt-out.
pub fn p2p_capable_from_env(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim), Some("1" | "true" | "yes"))
}

#[cfg(test)]
pub fn desktop_shell_info() -> ShellInfo {
    desktop_shell_info_for(None)
}

/// Read `CFBundleShortVersionString` from the enclosing macOS `.app` bundle's
/// `Info.plist` when running from an installed bundle whose binary was not
/// compiled with an explicit `OMT_OMTN_VERSION`.
#[cfg(target_os = "macos")]
fn macos_bundle_short_version() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let plist_path = exe.parent()?.parent()?.join("Info.plist");
    let raw = std::fs::read_to_string(plist_path).ok()?;
    let key = "<key>CFBundleShortVersionString</key>";
    let rest = raw.split_once(key)?.1;
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    let ver = rest[start..start + end].trim();
    (!ver.is_empty()).then(|| ver.to_string())
}

/// The omtn build version reported to omta and self-update checks. Release
/// pre-release builds (e.g. `5.11.1-beta.2`) pass `OMT_OMTN_VERSION` at
/// compile time so the shell identifies itself honestly without bumping
/// `omt_common::version::PROJECT` on the main train. On macOS, falls back to
/// the enclosing `.app/Contents/Info.plist` `CFBundleShortVersionString` before
/// `omt_common::version::PROJECT`.
pub fn omtn_build_version() -> &'static str {
    if let Some(v) = option_env!("OMT_OMTN_VERSION") {
        if !v.is_empty() {
            return v;
        }
    }
    #[cfg(target_os = "macos")]
    {
        static BUNDLE_VER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if let Some(v) = BUNDLE_VER.get_or_init(macos_bundle_short_version).as_deref() {
            return v;
        }
    }
    omt_common::version::PROJECT
}

/// The bundled web assets version embedded into this omtn binary. Beta builds
/// pass `OMT_WEB_ASSETS_VERSION` at compile time (matching the version stamped
/// into `web/static/*.html` by `make assemble`) so embedded-fallback diagnostics
/// never falsely report an older release baseline like `5.12.1`.
pub fn bundled_web_assets_version() -> &'static str {
    if let Some(v) = option_env!("OMT_WEB_ASSETS_VERSION") {
        if !v.is_empty() {
            return v;
        }
    }
    omt_common::version::WEB_ASSETS
}

/// Per-window shell info. `profile` is the window's bound profile (issue #18);
/// the capability bits themselves stay uniform across profiles.
pub fn desktop_shell_info_for(profile: Option<ShellProfileInfo>) -> ShellInfo {
    ShellInfo {
        multi_profile: true,
        admin_profile_picker: crate::multi_profile_supported(),
        directed_events: true,
        proxy_restart_reporting: true,
        profile,
        contract_version: omt_common::version::OMTN_CONTRACT,
        omtn_version: omtn_build_version().to_string(),
        platform: std::env::consts::OS.to_string(),
        mobile_shell: false,
        desktop_shell: true,
        workspace_first: true,
        remote_debug_direct: true,
        local_omtc_setup: !cfg!(feature = "app-store") && crate::multi_profile_supported(),
        split_view: true,
        split_windows: true,
        split_window_restore: true,
        agent_window: true,
        local_assets: true,
        soft_keyboard_capable: false,
        ws_proxy_available: true,
        ws_device_mux: true,
        shared_device_mux: true,
        tailscale_derp: true,
        account_direct_devices: true,
        native_shortcut_bridge: true,
        global_shortcut: true,
        p2p: p2p_capable_from_env(std::env::var("OMT_DISABLE_P2P").ok().as_deref()),
        oauth_session: false,
        oauth_handoff: false,
        installer_channel: !cfg!(feature = "app-store"),
        installer_apk: false,
        installer_reveal: !cfg!(feature = "app-store"),
        ssh_install: !cfg!(feature = "app-store"),
        ssh_install_version: if cfg!(feature = "app-store") { 0 } else { 2 },
        billing: false,
        files_save: true,
        files_save_as: true,
        files_save_raw: true,
        files_save_exists: true,
        peer_transfer: true,
        peer_local: true,
        ephemeral_shell: false,
        page_sessions: true,
        omtn_update_check: !cfg!(feature = "app-store"),
        omtn_store_update_check: cfg!(feature = "app-store"),
        app_store_managed: cfg!(feature = "app-store"),
        official_mirror_auto: true,
        mirror_unified_apply: !cfg!(feature = "app-store"),
        agent: AgentCaps {
            secrets: true,
            http: true,
            http_cancel: true,
            fs: true,
            mcp: cfg!(feature = "agent-mcp"),
            bash: !cfg!(feature = "app-store"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_shell_reports_per_window_proxy_restart() {
        // omta only clears a pending restart note on get/check when this
        // bit is present; an older shell keeps the note (it always
        // returned false there).
        assert!(desktop_shell_info().proxy_restart_reporting);
    }

    #[test]
    fn normalize_web_base_url_adds_trailing_slash() {
        let out =
            normalize_web_base_url("https://example.com/omt4280", false).expect("valid https root");
        assert_eq!(out, "https://example.com/omt4280/");
    }

    #[test]
    fn release_mode_rejects_non_https_url() {
        let err = normalize_web_base_url("http://example.com/omt4280/", false)
            .expect_err("release mode should reject plain http");
        assert!(err.contains("https"), "unexpected err: {err}");
    }

    #[test]
    fn debug_mode_accepts_local_http_hosts() {
        let out = normalize_web_base_url("http://127.0.0.1:8080/omt4280", true)
            .expect("debug mode should allow loopback http");
        assert_eq!(out, "http://127.0.0.1:8080/omt4280/");
    }

    /// codex round 3: a debug build accepts plain http for loopback only.
    /// The emulator alias 10.0.2.2 routes to another machine on a desktop.
    #[test]
    fn debug_mode_plain_http_is_loopback_only() {
        for host in ["localhost", "127.0.0.1"] {
            let out = normalize_web_base_url(&format!("http://{host}:8080/omt4280"), true)
                .expect("loopback http is a debug-build exception");
            assert_eq!(out, format!("http://{host}:8080/omt4280/"));
        }
        for host in ["10.0.2.2", "192.168.1.8", "omt.example.test"] {
            let err = normalize_web_base_url(&format!("http://{host}:8080/"), true)
                .expect_err("only loopback may be plain http, even in a debug build");
            assert!(err.contains("https"), "{host}: {err}");
        }
        // Release builds: https only, loopback or not.
        assert!(normalize_web_base_url("http://127.0.0.1:8080/", false).is_err());
    }

    #[test]
    fn p2p_kill_switch_env_gates_the_capability_bit() {
        assert!(p2p_capable_from_env(None));
        assert!(p2p_capable_from_env(Some("")));
        assert!(p2p_capable_from_env(Some("0")));
        assert!(p2p_capable_from_env(Some("false")));
        assert!(!p2p_capable_from_env(Some("1")));
        assert!(!p2p_capable_from_env(Some(" true ")));
        assert!(!p2p_capable_from_env(Some("yes")));
    }

    /// gitea#27: the desktop startup self-update check is opt-in — an absent
    /// desktop.json key reads as OFF; explicit values always win.
    #[test]
    fn omtn_startup_check_defaults_off_and_roundtrips() {
        // Constant by design (a product pin): silence clippy::assertions_on_constants.
        #[allow(clippy::assertions_on_constants)]
        let default_off = !DESKTOP_OMTN_STARTUP_CHECK_DEFAULT;
        assert!(default_off);
        assert!(!read_omtn_startup_check_from_value(&serde_json::json!({})));
        assert!(!read_omtn_startup_check_from_value(&serde_json::json!({
            "omtn_startup_check_enabled": null,
        })));
        let mut cfg = serde_json::json!({});
        write_omtn_startup_check_to_value(&mut cfg, true);
        assert!(read_omtn_startup_check_from_value(&cfg));
        write_omtn_startup_check_to_value(&mut cfg, false);
        assert!(!read_omtn_startup_check_from_value(&cfg));
    }

    /// The update channel defaults to the official GitHub catalog; a stored
    /// URL wins; blank values read as "not configured" (default channel).
    #[test]
    fn omtn_update_catalog_url_default_and_configured() {
        assert_eq!(
            omtn_update_catalog_url_from_value(&serde_json::json!({})),
            DEFAULT_OMTN_UPDATE_CATALOG_URL
        );
        assert!(!omtn_update_catalog_url_configured_from_value(
            &serde_json::json!({})
        ));
        let cfg = serde_json::json!({"omtn_update_catalog_url": " https://mirror.example.com/omtd/metainfo.json "});
        // Effective URL keeps the stored raw string (it was normalized at
        // write time); the configured flag is whitespace-insensitive.
        assert_eq!(
            omtn_update_catalog_url_from_value(&cfg),
            " https://mirror.example.com/omtd/metainfo.json "
        );
        assert!(omtn_update_catalog_url_configured_from_value(&cfg));
        for blank in ["", "   "] {
            let cfg = serde_json::json!({"omtn_update_catalog_url": blank});
            assert!(!omtn_update_catalog_url_configured_from_value(&cfg));
        }
    }

    /// None leaves the field alone, Some("") resets to default, Some(url)
    /// writes — the patch semantics omtn_update_check_set relies on.
    #[test]
    fn write_omtn_update_source_patch_semantics() {
        let mut cfg = serde_json::json!({
            "omtn_update_catalog_url": "https://mirror.example.com/omtd/metainfo.json",
            "omtn_update_pubkey_b64": "QUJD",
        });
        // Untouched (None) fields survive a partial patch.
        write_omtn_update_source_to_value(
            &mut cfg,
            Some("https://mirror2.example.com/m.json"),
            None,
        );
        assert_eq!(
            cfg["omtn_update_catalog_url"].as_str(),
            Some("https://mirror2.example.com/m.json")
        );
        assert_eq!(cfg["omtn_update_pubkey_b64"].as_str(), Some("QUJD"));
        // Some("") clears only that field.
        write_omtn_update_source_to_value(&mut cfg, Some(""), None);
        assert!(cfg.get("omtn_update_catalog_url").is_none());
        assert_eq!(cfg["omtn_update_pubkey_b64"].as_str(), Some("QUJD"));
        write_omtn_update_source_to_value(&mut cfg, None, Some("  "));
        assert!(cfg.get("omtn_update_pubkey_b64").is_none());
        // Neither field passed: nothing changes.
        write_omtn_update_source_to_value(&mut cfg, None, None);
        assert!(cfg.get("omtn_update_catalog_url").is_none());
    }

    #[test]
    fn normalize_omtn_update_catalog_url_policy() {
        assert!(
            normalize_omtn_update_catalog_url("https://mirror.example.com/omtd/metainfo.json")
                .is_ok()
        );
        // Scheme, credentials, fragments — the same constraints the omta
        // channel's manifest URL enforces.
        assert!(
            normalize_omtn_update_catalog_url("http://mirror.example.com/m.json")
                .unwrap_err()
                .contains("https")
        );
        assert!(
            normalize_omtn_update_catalog_url("https://user:pw@mirror.example.com/m.json")
                .unwrap_err()
                .contains("credentials")
        );
        assert!(
            normalize_omtn_update_catalog_url("https://mirror.example.com/m.json#frag")
                .unwrap_err()
                .contains("fragment")
        );
        assert!(normalize_omtn_update_catalog_url("not a url").is_err());
        assert!(normalize_omtn_update_catalog_url("").is_err());
    }

    /// A pin key must be standard base64 of exactly 32 bytes; the returned
    /// pair is (canonical b64, sha256-hex fingerprint).
    #[test]
    fn normalize_omtn_update_pubkey_accepts_only_32_byte_keys() {
        use base64::Engine as _;
        let key_32 = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let (canonical, fingerprint) =
            normalize_omtn_update_pubkey(&key_32).expect("32-byte key accepted");
        assert_eq!(canonical, key_32);
        assert_eq!(fingerprint.len(), 64);
        assert!(fingerprint.chars().all(|c| c.is_ascii_hexdigit()));
        // Wrong length and junk are rejected with actionable messages.
        assert!(normalize_omtn_update_pubkey(
            &base64::engine::general_purpose::STANDARD.encode([7u8; 31])
        )
        .unwrap_err()
        .contains("32 bytes"));
        assert!(normalize_omtn_update_pubkey("!!!")
            .unwrap_err()
            .contains("base64"));
    }

    #[test]
    fn desktop_shell_info_advertises_versioned_desktop_capabilities() {
        let info = desktop_shell_info();
        assert_eq!(info.contract_version, omt_common::version::OMTN_CONTRACT);
        assert_eq!(info.omtn_version, omt_common::version::PROJECT);
        assert_eq!(info.platform, std::env::consts::OS);
        assert!(info.desktop_shell);
        assert!(info.split_windows);
        assert!(info.split_window_restore);
        assert!(!info.mobile_shell);
        assert!(info.local_assets);
        assert!(info.ws_proxy_available);
        assert!(info.native_shortcut_bridge);
        assert!(info.global_shortcut);
        assert!(info.p2p);
        assert_eq!(info.installer_channel, !cfg!(feature = "app-store"));
        assert!(!info.installer_apk);
        assert_eq!(info.installer_reveal, !cfg!(feature = "app-store"));
        assert_eq!(info.ssh_install, !cfg!(feature = "app-store"));
        // Files tab save bridge ships on desktop from day one (#30).
        assert!(info.files_save);
        // Desktop is the free funnel (#203): never billing/quota-gated.
        assert!(!info.billing);
        // gitea#27: the shell's own update-check commands exist here.
        assert_eq!(info.omtn_update_check, !cfg!(feature = "app-store"));
        assert_eq!(info.omtn_store_update_check, cfg!(feature = "app-store"));
        assert_eq!(info.app_store_managed, cfg!(feature = "app-store"));
        assert!(info.official_mirror_auto);
        assert!(info.agent.secrets);
        assert!(info.agent.http);
        assert!(info.agent.http_cancel);
        assert!(info.agent.fs);
        assert_eq!(info.agent.mcp, cfg!(feature = "agent-mcp"));
    }
}
