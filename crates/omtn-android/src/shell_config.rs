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
    /// `agent_fs_*` (sandboxed filesystem grants, §5.2) — the built-in
    /// app-workspace grant on mobile.
    pub fs: bool,
    /// `agent_mcp_*` (registry-driven MCP processes, §5.3) — false on
    /// mobile: every agent_mcp_* command is a symmetric "not supported"
    /// stub there.
    pub mcp: bool,
    /// `agent_local_bash` (desktop-only; always false on mobile).
    pub bash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ShellInfo {
    pub contract_version: u32,
    pub omtn_version: String,
    pub platform: String,
    pub mobile_shell: bool,
    pub desktop_shell: bool,
    pub workspace_first: bool,
    pub mobile_workspace_accounts: bool,
    pub remote_debug_direct: bool,
    pub split_view: bool,
    pub local_assets: bool,
    pub soft_keyboard_capable: bool,
    pub ws_proxy_available: bool,
    /// Native ws_proxy allows multiplexing `@device/<id>` and multiple terminal
    /// sessions over a single physical WebSocket connection (v5.0.2+). Mobile
    /// shells <= 5.0.1 pinned each DeviceStream to a single sid and omit this
    /// flag, so omta falls back to 1-WS-per-stream when running on old shells.
    pub ws_device_mux: bool,
    pub tailscale_derp: bool,
    pub account_direct_devices: bool,
    pub local_direct_devices: bool,
    pub native_shortcut_bridge: bool,
    /// `set_global_shortcut` — always false on mobile (no OS-global hotkey).
    /// Mirrors omtn-desktop's field so omta reads one shape from either shell.
    pub global_shortcut: bool,
    /// #208 P2P data plane driver commands — mobile gains a data plane that
    /// strictly LOSES a Tauri IPC hop (browser WS → omts → omtc becomes
    /// direct channel). Same shape as omtn-desktop's bit.
    pub p2p: bool,
    /// `open_oauth_session` — OAuth consent surface with automatic return
    /// (iOS ASWebAuthenticationSession; Android ACTION_VIEW + the
    /// omt-oauth intent-filter). The callback page's scheme hop closes the
    /// sign-in sheet by itself; plain `open_external_url` sheets an
    /// SFSafariViewController that no page can dismiss. Always true on
    /// this crate's builds; mirrors omtn-desktop's field so omta reads one
    /// shape from either shell.
    pub oauth_session: bool,
    /// OAuth handback (issue #16 W1-01 step 2): the shell reads the
    /// `omt-oauth://callback` return link and hands `{ code, state }` to the
    /// page — Android from the Activity intent (a window CustomEvent), iOS
    /// from the ASWebAuthenticationSession completion (a Tauri event). The
    /// callback page then never redeems a flow itself. Always true on this
    /// crate's builds; mirrors omtn-desktop's field so omta reads one shape
    /// from either shell — an older shell simply lacks the bit, and omta
    /// keeps polling omts as before.
    pub oauth_handoff: bool,
    pub android_oauth_profile: bool,
    /// Installer progress Channel (see omtn-desktop). Only available when
    /// the `apk-installer` feature compiles the native download pipeline;
    /// without it mobile downloads hand off to the system browser.
    pub installer_channel: bool,
    /// `installer_download_save` without a save dialog — the Android APK
    /// pipeline commits straight into the system Downloads collection
    /// (MediaStore). Compiled only with the `apk-installer` feature: our
    /// omtd channel enables it, a future Google Play build ships without
    /// it (store policy forbids self-update downloads). Always false on
    /// desktop and iOS. Mirrors omtn-desktop's field so omta reads one
    /// shape from either shell.
    pub installer_apk: bool,
    /// `installer_download_reveal` — desktop only (no desktop file manager
    /// on mobile). Always false here; mirrors omtn-desktop's field.
    pub installer_reveal: bool,
    /// SSH install channel (gitea oh-my-term#5) — desktop only; always
    /// false on mobile (omta falls back to the copy-paste command).
    pub ssh_install: bool,
    /// Google Play Billing + the concurrent terminal-stream quota (issue
    /// #229) — true only on the Play store variant (`make dist-mobile-play`
    /// → `--features billing`). The omtd channel and desktop are the free
    /// funnel (#203) and never gate. omta feature-detects; no OMTN_CONTRACT
    /// bump (same pattern as the other capability bits).
    pub billing: bool,
    /// `omtn_update_check_settings` / `omtn_update_check_set` — the shell's
    /// own startup update-check policy storage behind the Sources & Updates
    /// omtn block (gitea#27). Mobile keeps the read/write pair only: updates
    /// are store-managed, so there is no native check command here (omta
    /// renders the store note instead of a "check now" button). omta
    /// feature-detects the bit and hides the block on older shells; no
    /// OMTN_CONTRACT bump. Mirrors omtn-desktop's field.
    pub omtn_update_check: bool,
    pub omtn_store_update_check: bool,
    /// `omta_update_channel_validate` — the side-effect-free candidate
    /// probe behind the Sources & Updates custom-mirror add/verify. Mobile
    /// shells shipped the command starting with the 4.2.35 train (before
    /// that the add form was desktop-only); omta feature-detects the bit
    /// and keeps the direct-save fallback on older shells. Capability-bit
    /// pattern, no OMTN_CONTRACT bump (a bump would block older shells
    /// from OTA-ing an omta that merely falls back without the probe).
    pub omta_channel_validate: bool,
    /// Built-in official HTTPS mirrors (GitHub / Gitee / gh-proxy) can be
    /// probed and switched silently without a native confirmation dialog when
    /// the pinned signing key and HTTPS-only policy are unchanged.
    pub official_mirror_auto: bool,
    /// Files tab save bridge (oh-my-term#30) — the `save_file_*` commands
    /// are registered and DownloadsSink placement is available. True on
    /// Android builds only: iOS has no placement yet, so its bit reads false
    /// and omta degrades to an explicit "shell too old to save" toast
    /// instead of a silently dropped download. API < 29 is rejected at
    /// `save_file_begin` runtime (same message family as the installer).
    /// Mirrors omtn-desktop's field so omta reads one shape from either
    /// shell; no OMTN_CONTRACT bump (capability-bit pattern).
    pub files_save: bool,
    pub files_save_as: bool,
    /// `save_file_write` accepts Tauri v2 raw binary IPC payloads (zero Base64).
    pub files_save_raw: bool,
    /// `save_file_exists` checks persisted download handles across restarts.
    pub files_save_exists: bool,
    /// Peer transfer is desktop-only in Phase 1 (mobile lands in Phase 3);
    /// the bit stays false until the Android/iOS service ships.
    pub peer_transfer: bool,
    pub peer_local: bool,
    /// Built-in ephemeral local shell + SSH client (`ephemeral_shell_*`):
    /// pure-Rust sandboxed shell running inside the mobile app process (exits
    /// immediately when the app closes). True on mobile; false on desktop.
    pub ephemeral_shell: bool,
    /// Native embedded Page Sessions — desktop only (always false on mobile).
    pub page_sessions: bool,
    pub agent: AgentCaps,
}

/// gitea#27: mobile defaults the startup check OFF, same as desktop —
/// review follow-up: mobile has NO in-shell check implementation (the store
/// owns updates; an in-app update prompt would be its own batch), so a
/// default-ON flag would be a toggle that visibly does nothing. The
/// 2026-09-19 ruling "if it works, don't update" applies to every shell
/// form. Storage persists "1"/"0" bytes through `crate::storage`; the flag
/// is forward-looking for a future store-prompt integration.
pub const MOBILE_OMTN_STARTUP_CHECK_DEFAULT: bool = false;

/// Map a stored raw value onto the flag: explicit `b"1"` opts in, explicit
/// `b"0"` opts out, anything else (including absent) reads as the
/// store-build default. Pure so the host test gates can pin the default
/// without the mobile storage backend.
pub fn omtn_startup_check_from_stored(raw: Option<&[u8]>) -> bool {
    match raw {
        Some(b"1") => true,
        Some(b"0") => false,
        _ => MOBILE_OMTN_STARTUP_CHECK_DEFAULT,
    }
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

    if let Some(stripped) = strip_known_entry_html(url.path()) {
        url.set_path(&stripped);
    }

    if !url.path().ends_with('/') {
        let next_path = format!("{}/", url.path());
        url.set_path(&next_path);
    }

    Ok(url.to_string())
}

/// Resolve a previously validated web root without touching the network.
///
/// All native `web_base_url` writers call `validate_web_base_url`, so startup
/// needs to re-check only the local URL shape. Reachability is proved by the
/// WebView navigation itself; Android Back recovery remains available if a
/// deployment later moves or becomes unavailable.
pub fn cached_startup_url(saved: Option<&str>, allow_dev_http: bool) -> Option<String> {
    saved.and_then(|url| normalize_web_base_url(url, allow_dev_http).ok())
}

/// issue #16 W5-05: the server root that is about to be PROBED natively
/// (`GET <root>api/v1/version`, outside the page's CSP) must be a bare
/// root — no credentials, query string or fragment. The page hands this
/// command its URL, so a query string would be a way to send page data to
/// any host that answers; none of the three belongs in a root anyway (every
/// derived URL is `<root><path>`). Only the probe path is strict: reading
/// an already-saved root stays on the lenient `normalize_web_base_url`, so
/// a legacy value cannot lock anyone out at startup.
/// Refusals are `code: detail` — the onboarding page translates by the code
/// (codex round 3).
pub fn assert_probeable_web_base_url(raw: &str) -> Result<(), String> {
    let url = Url::parse(raw.trim()).map_err(|e| format!("server_url_invalid: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "server_url_has_credentials: the server address must not embed credentials".to_string(),
        );
    }
    if url.query().is_some() {
        return Err(
            "server_url_has_query: the server address must not carry a query string".to_string(),
        );
    }
    if url.fragment().is_some() {
        return Err(
            "server_url_has_fragment: the server address must not carry a fragment".to_string(),
        );
    }
    Ok(())
}

fn strip_known_entry_html(path: &str) -> Option<String> {
    for suffix in ["/index.html", "/terminal.html", "/onboarding.html"] {
        if let Some(prefix) = path.strip_suffix(suffix) {
            if prefix.is_empty() {
                return Some("/".to_string());
            }
            return Some(format!("{prefix}/"));
        }
    }
    None
}

fn is_allowed_dev_http_host(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1" | "10.0.2.2"))
}

/// The rule for a root the PAGE submits (onboarding input, the storage
/// bridge): normalized, bare, and reachable.
pub async fn validate_web_base_url(url: &str, allow_dev_http: bool) -> Result<String, String> {
    let normalized = normalize_web_base_url(url, allow_dev_http)?;
    // issue #16 W5-05: nothing but a bare root gets a native GET.
    assert_probeable_web_base_url(url)?;
    probe_web_base_url(&normalized).await
}

/// issue #16 (codex round 3): the startup rule for a root an OLDER build
/// left under the legacy `server_url` key. That is stored configuration, not
/// a page submission, so the bare-root check above does not apply to it —
/// but only a root that can be made clean SAFELY is migrated: a URL fragment
/// never reaches the server, so it is dropped. Credentials or a query string
/// are part of how that deployment is reached; such a value is left exactly
/// as stored (the legacy key stays, onboarding shows it) for the user to
/// edit, and nothing is requested from it.
pub async fn migrate_legacy_web_base_url(saved: &str, allow_dev_http: bool) -> Option<String> {
    let cleaned = clean_legacy_root(saved)?;
    let normalized = normalize_web_base_url(&cleaned, allow_dev_http).ok()?;
    probe_web_base_url(&normalized).await.ok()
}

/// A legacy root minus its fragment; `None` when it carries credentials or a
/// query string (not safely derivable).
fn clean_legacy_root(saved: &str) -> Option<String> {
    let mut url = Url::parse(saved.trim()).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
        return None;
    }
    url.set_fragment(None);
    Some(url.to_string())
}

/// issue #16 (codex round 4): the legacy `server_url` an older build left
/// behind while there is no current `web_base_url` — exactly what the rule
/// above could not migrate (credentials, a query string, or a probe that
/// failed). The onboarding form shows it AS STORED so the user edits the
/// old address instead of retyping it. Backfill only: nothing is requested
/// from it here, and the startup getters keep answering `None` for it, so
/// the page never opens terminal.html with an unvalidated root.
pub fn pending_legacy_server_url(
    web_base_url: Option<&[u8]>,
    legacy_server_url: Option<&[u8]>,
) -> Option<String> {
    if web_base_url.is_some() {
        return None;
    }
    legacy_server_url
        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
        .filter(|saved| !saved.trim().is_empty())
}

/// The reachability probe: `GET <root>api/v1/version` must answer 2xx.
async fn probe_web_base_url(normalized: &str) -> Result<String, String> {
    let builder = reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(std::time::Duration::from_secs(10));
    // Match onboarding.rs / ws_proxy: debug builds accept self-signed certs so
    // the app can onboard against test environments (e.g. the self-signed e2e
    // omts). Release builds stay strict.
    #[cfg(debug_assertions)]
    let builder = builder.danger_accept_invalid_certs(true);
    let client = builder
        .build()
        .map_err(|e| format!("http client build failed: {e}"))?;

    let version_url = format!("{normalized}api/v1/version");
    let version_resp = client
        .get(&version_url)
        .send()
        .await
        .map_err(|e| format!("omts version endpoint connection error: {e}"))?;
    if !version_resp.status().is_success() {
        return Err(format!(
            "omts version endpoint returned {}",
            version_resp.status()
        ));
    }
    Ok(normalized.to_string())
}

/// The omtn build version reported to omta and self-update checks. Pre-release
/// builds (e.g. `5.11.2-beta.1`) pass `OMT_OMTN_VERSION` at compile time so
/// the shell identifies itself honestly without mutating `PROJECT` on main.
pub fn omtn_build_version() -> &'static str {
    match option_env!("OMT_OMTN_VERSION") {
        Some(v) if !v.is_empty() => v,
        _ => omt_common::version::PROJECT,
    }
}

/// The omta bundle version shipped inside this mobile build. Pre-release builds
/// can pass `OMT_BUNDLED_OMTA_VERSION` (e.g. `5.11.5-beta.16`) so upgrading
/// over an existing stable install refreshes `web/active/` automatically.
pub fn bundled_omta_version() -> &'static str {
    match option_env!("OMT_BUNDLED_OMTA_VERSION") {
        Some(v) if !v.is_empty() => v,
        _ => omt_common::version::WEB_ASSETS,
    }
}

pub fn mobile_shell_info() -> ShellInfo {
    // One mobile crate, two platforms with different input stories:
    //
    // * Android — the native shortcut bridge derives printable keys without
    //   Ctrl/Meta via Kotlin; the WebView system keyboard participates when
    //   the omta soft keyboard is collapsed (inputmode flips back to "").
    // * iOS — the soft keyboard is the ONLY input surface: focusing the
    //   textarea would raise WKWebView's system keyboard whose form-assistant
    //   bar (up/down + Done pill) floats over the terminal with no way to
    //   hide it. omta keeps inputmode=none permanently there (see the
    //   `systemKeyboardAllowed` host hook) and the soft keyboard auto-shows
    //   collapsed on narrow screens.
    #[cfg(target_os = "ios")]
    let (platform, native_shortcut_bridge) = ("ios", false);
    #[cfg(not(target_os = "ios"))]
    let (platform, native_shortcut_bridge) = ("android", true);
    ShellInfo {
        contract_version: omt_common::version::OMTN_CONTRACT,
        omtn_version: omtn_build_version().to_string(),
        platform: platform.to_string(),
        mobile_shell: true,
        desktop_shell: false,
        workspace_first: true,
        mobile_workspace_accounts: true,
        remote_debug_direct: true,
        split_view: true,
        local_assets: true,
        soft_keyboard_capable: true,
        ws_proxy_available: true,
        ws_device_mux: true,
        tailscale_derp: true,
        account_direct_devices: true,
        local_direct_devices: true,
        native_shortcut_bridge,
        global_shortcut: false,
        p2p: true,
        oauth_session: true,
        oauth_handoff: true,
        android_oauth_profile: cfg!(target_os = "android"),
        installer_channel: cfg!(all(target_os = "android", feature = "apk-installer")),
        installer_apk: cfg!(all(target_os = "android", feature = "apk-installer")),
        installer_reveal: false,
        ssh_install: false,
        billing: false,
        omtn_update_check: true,
        omtn_store_update_check: cfg!(target_os = "ios")
            || cfg!(all(target_os = "android", not(feature = "apk-installer"))),
        omta_channel_validate: true,
        official_mirror_auto: true,
        files_save: cfg!(target_os = "android"),
        files_save_as: false,
        // Tauri v2 hardcodes `canUseCustomProtocol = osName !== 'android'` because
        // Android WebView cannot read fetch POST bodies, so `invoke` always goes
        // over `postMessage` JSON where Base64 (1.33x) beats Uint8Array's JSON
        // integer-array serialization (3.5x). Keep raw binary IPC desktop-only.
        files_save_raw: false,
        files_save_exists: cfg!(target_os = "android"),
        // gitea #19 Phase 3: direct peer transfer on mobile. Store builds
        // additionally gate the UI on the billing entitlement (web paywall);
        // direct/sideload builds expose no billing capability and are
        // unlocked, same as desktop.
        peer_transfer: true,
        peer_local: true,
        ephemeral_shell: true,
        page_sessions: cfg!(any(target_os = "android", target_os = "ios")),
        // The agent harness rides the default `agent` feature on mobile builds
        // (opt-in / off by default in omta Settings → Osan). MCP process
        // spawning stays desktop-only (`mcp: false`).
        agent: AgentCaps {
            secrets: cfg!(feature = "agent"),
            http: cfg!(feature = "agent"),
            http_cancel: cfg!(feature = "agent"),
            fs: cfg!(feature = "agent"),
            mcp: false,
            bash: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_web_base_url_adds_trailing_slash() {
        let out =
            normalize_web_base_url("https://example.com/omt4280", false).expect("valid https root");
        assert_eq!(out, "https://example.com/omt4280/");
    }

    #[test]
    fn normalize_web_base_url_strips_index_html_suffix() {
        let out = normalize_web_base_url("https://example.com/omt4280/index.html", false)
            .expect("index.html URL should normalize to web root");
        assert_eq!(out, "https://example.com/omt4280/");
    }

    #[test]
    fn release_mode_rejects_non_https_url() {
        let err = normalize_web_base_url("http://example.com/omt4280/", false)
            .expect_err("release mode should reject plain http");
        assert!(err.contains("https"), "unexpected err: {err}");
    }

    #[test]
    fn cached_startup_url_normalizes_a_previously_validated_root_locally() {
        let out = cached_startup_url(Some("https://example.com/omt4280"), false);
        assert_eq!(out.as_deref(), Some("https://example.com/omt4280/"));
    }

    #[test]
    fn cached_startup_url_rejects_an_invalid_or_missing_root_locally() {
        assert_eq!(cached_startup_url(None, false), None);
        assert_eq!(
            cached_startup_url(Some("http://example.com/omt4280"), false),
            None
        );
    }

    // issue #16 W5-05: onboarding_validate_server_url GETs a page-supplied
    // root natively, outside the page's CSP. A root carrying a query string,
    // fragment or credentials is refused BEFORE any request goes out (the
    // message proves it: a missing check would surface as a connection
    // error on these unreachable roots).
    #[test]
    fn server_root_probe_refuses_decorated_urls_before_any_request() {
        for (raw, code) in [
            ("https://example.com/omt4280/?token=leak", "server_url_has_query"),
            ("https://example.com/omt4280/#frag", "server_url_has_fragment"),
            ("https://user:pw@example.com/omt4280/", "server_url_has_credentials"),
            ("http://127.0.0.1:1/omt4280/?x=1", "server_url_has_query"),
        ] {
            let err = tauri::async_runtime::block_on(validate_web_base_url(raw, true))
                .expect_err("a decorated root must not be probed");
            // A stable code for the page, the reason as the detail.
            assert!(err.starts_with(&format!("{code}: ")), "{raw}: {err}");
        }
    }

    /// codex round 3: a root an older build stored under the legacy key is
    /// migrated by its own rule, entered the way startup does. A fragment is
    /// dropped (it never reaches the server) and the clean root is probed;
    /// credentials or a query string stay as stored for the user to edit —
    /// the user is not silently re-onboarded with an empty form, and nothing
    /// is requested from a value that will not be migrated anyway.
    #[tokio::test]
    async fn a_legacy_root_is_migrated_by_its_own_rule() {
        use std::io::{Read, Write};
        fn serve_200() -> (std::net::SocketAddr, std::sync::mpsc::Receiver<String>) {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut buf = [0_u8; 2048];
                    let n = stream.read(&mut buf).unwrap();
                    let first = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let _ = tx.send(first);
                    let body = r#"{"project":"3.40.1"}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            (addr, rx)
        }

        // Fragment: dropped, then the clean root is probed and migrated.
        let (addr, requests) = serve_200();
        let root = format!("http://127.0.0.1:{}/omt4280", addr.port());
        let out = crate::resolve_saved_web_base_url(Some(format!("{root}/#section").as_bytes()), None, true)
            .await;
        // (the current-key branch stays lenient and unchanged: the value is
        // used as stored, fragment included)
        assert_eq!(out.as_deref(), Some(format!("{root}/#section").as_str()));
        let out = crate::resolve_saved_web_base_url(None, Some(format!("{root}/#section").as_bytes()), true)
            .await;
        assert_eq!(
            out.as_deref(),
            Some(format!("{root}/").as_str()),
            "a legacy root with a fragment migrates as the clean root"
        );
        let seen: Vec<String> = requests.try_iter().collect();
        assert_eq!(
            seen,
            ["GET /omt4280/api/v1/version HTTP/1.1"],
            "exactly the clean root's version endpoint was probed"
        );

        // Credentials / query string: kept as stored, nothing requested.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let quiet = format!("http://127.0.0.1:{}/omt4280", listener.local_addr().unwrap().port());
        for kept in [
            format!("{quiet}/?token=x"),
            format!("http://user:pw@127.0.0.1:{}/omt4280/", listener.local_addr().unwrap().port()),
        ] {
            assert_eq!(
                crate::resolve_saved_web_base_url(None, Some(kept.as_bytes()), true).await,
                None,
                "{kept} is not migrated — the user edits it"
            );
        }
        assert!(listener.accept().is_err(), "nothing was requested from the kept values");

        // codex round 4: what the startup rule refuses to migrate is what the
        // form is handed to edit — as stored, with no request — while the
        // startup getter keeps answering `None` (the page must not launch
        // terminal.html with it).
        for kept in [
            format!("{quiet}/?token=x"),
            format!("http://user:pw@127.0.0.1:{}/omt4280/", listener.local_addr().unwrap().port()),
        ] {
            assert_eq!(
                pending_legacy_server_url(None, Some(kept.as_bytes())).as_deref(),
                Some(kept.as_str()),
                "{kept} is offered to the form as stored"
            );
        }
        assert!(listener.accept().is_err(), "the pending value was never requested");

        // The page-submitted path stays strict for all three.
        for raw in [
            format!("{root}/#section"),
            format!("{root}/?token=x"),
            "http://user:pw@127.0.0.1:1/omt4280/".to_string(),
        ] {
            assert!(validate_web_base_url(&raw, true).await.is_err(), "{raw}");
        }

        // Submitted unchanged, the kept root is refused before any request;
        // once the user has removed the query string it is probed (through
        // the strict path) and accepted — only that is written as the new key.
        let before: Vec<String> = requests.try_iter().collect();
        assert!(before.is_empty(), "nothing requested so far: {before:?}");
        let refused = validate_web_base_url(&format!("{quiet}/?token=x"), true).await;
        match refused {
            Err(err) if err.starts_with("server_url_has_query:") => {}
            other => panic!("refused by its code, got {other:?}"),
        }
        assert!(listener.accept().is_err(), "the refusal came before any request");
        assert_eq!(
            validate_web_base_url(&format!("{root}/"), true).await.unwrap(),
            format!("{root}/"),
            "the edited root passes the strict submit path"
        );
        assert_eq!(
            requests.try_iter().collect::<Vec<String>>(),
            ["GET /omt4280/api/v1/version HTTP/1.1"],
            "exactly the edited root's version endpoint was probed"
        );
    }

    /// codex round 4: the form gets the kept legacy root and nothing else —
    /// a current root, a blank legacy value or invalid UTF-8 leave it empty.
    #[test]
    fn pending_server_url_is_the_kept_legacy_root_and_nothing_else() {
        let kept = "http://user:pw@example.com/omt4280/?token=x";
        assert_eq!(
            pending_legacy_server_url(None, Some(kept.as_bytes())).as_deref(),
            Some(kept),
            "as stored — credentials and query string included, for the user to edit"
        );
        assert_eq!(pending_legacy_server_url(None, Some(b"   ")), None);
        assert_eq!(pending_legacy_server_url(None, Some(&[0xff, 0xfe][..])), None);
        assert_eq!(pending_legacy_server_url(None, None), None);
        assert_eq!(
            pending_legacy_server_url(Some(b"https://current.example.com/omt/"), Some(kept.as_bytes())),
            None,
            "a current root leaves nothing pending"
        );
    }

    #[test]
    fn legacy_saved_root_still_reads_back_at_startup() {
        // Only the probe is strict: a root saved by an older build keeps
        // loading, it just cannot be re-validated as-is.
        let legacy = "https://example.com/omt4280/?legacy=1";
        assert_eq!(
            cached_startup_url(Some(legacy), false).as_deref(),
            Some("https://example.com/omt4280/?legacy=1")
        );
        assert!(assert_probeable_web_base_url(legacy).is_err());
    }

    #[test]
    fn debug_mode_accepts_local_http_hosts() {
        let out = normalize_web_base_url("http://10.0.2.2:8080/omt4280", true)
            .expect("debug mode should allow emulator http");
        assert_eq!(out, "http://10.0.2.2:8080/omt4280/");
    }

    #[test]
    fn mobile_shell_info_advertises_versioned_mobile_capabilities() {
        let info = mobile_shell_info();
        assert_eq!(info.contract_version, omt_common::version::OMTN_CONTRACT);
        assert_eq!(info.omtn_version, omtn_build_version());
        assert_eq!(info.platform, "android");
        assert!(info.mobile_shell);
        assert!(!info.desktop_shell);
        assert!(info.local_assets);
        assert!(info.soft_keyboard_capable);
        assert!(info.ws_proxy_available);
        assert!(info.p2p);
        assert!(info.native_shortcut_bridge);
        // Agent bits: structurally always present; true when the default
        // `agent` feature is enabled.
        assert_eq!(info.agent.secrets, cfg!(feature = "agent"));
        assert_eq!(info.agent.http, cfg!(feature = "agent"));
        assert_eq!(info.agent.http_cancel, cfg!(feature = "agent"));
        assert_eq!(info.agent.fs, cfg!(feature = "agent"));
        assert!(!info.agent.mcp, "mobile shells have no MCP process support");
        // The host-test build carries no apk-installer feature; the bit must
        // be structurally present on both shells either way.
        assert!(!info.installer_apk);
        assert!(!info.installer_reveal);
        // issue #16 W1-01 step 2: every mobile build can hand a sign-in
        // result back; the platform picks the channel on the page side.
        assert!(info.oauth_handoff);
        assert!(!info.installer_channel);
        // Billing is disabled across all mobile builds (v5.5.0).
        assert!(!info.billing);
        // The custom-mirror validate probe rides the 4.2.35+ mobile shells
        // unconditionally (no feature gate).
        assert!(info.omta_channel_validate);
        assert!(info.official_mirror_auto);
        // gitea#27: the shell's own update-check policy commands exist here.
        assert!(info.omtn_update_check);
        assert!(info.ephemeral_shell);
        assert_eq!(
            info.omtn_store_update_check,
            cfg!(target_os = "ios")
                || cfg!(all(target_os = "android", not(feature = "apk-installer")))
        );
    }

    /// gitea#27 (review follow-up): mobile defaults OFF like desktop —
    /// mobile has no in-shell check implementation yet (the store owns
    /// updates), so a default-ON flag would visibly do nothing. An explicit
    /// stored "1" still opts in (forward-looking). Garbage reads as the
    /// default, never as "on" by accident of parsing.
    #[test]
    fn omtn_startup_check_mobile_default_is_off() {
        // Constant by design (a product pin): silence clippy::assertions_on_constants.
        #[allow(clippy::assertions_on_constants)]
        let default_off = !MOBILE_OMTN_STARTUP_CHECK_DEFAULT;
        assert!(default_off);
        assert!(!omtn_startup_check_from_stored(None));
        assert!(omtn_startup_check_from_stored(Some(b"1")));
        assert!(!omtn_startup_check_from_stored(Some(b"0")));
        assert!(!omtn_startup_check_from_stored(Some(b"garbage")));
        assert!(!omtn_startup_check_from_stored(Some(b"")));
    }

    #[tokio::test]
    async fn validate_web_base_url_accepts_emulator_loopback_root_in_dev_mode() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener addr");
        std::thread::spawn(move || {
            for _ in 0..1 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0_u8; 2048];
                let n = std::io::Read::read(&mut stream, &mut buf).expect("read request");
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body, content_type) = match path {
                    "/omt4280/api/v1/version" => {
                        ("200 OK", r#"{"project":"3.40.1"}"#, "application/json")
                    }
                    _ => ("404 Not Found", "missing", "text/plain"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                std::io::Write::write_all(&mut stream, response.as_bytes())
                    .expect("write response");
            }
        });

        let out = validate_web_base_url(&format!("http://127.0.0.1:{}/omt4280", addr.port()), true)
            .await
            .expect("dev loopback root should validate");
        assert_eq!(out, format!("http://127.0.0.1:{}/omt4280/", addr.port()));
    }
}

#[cfg(test)]
mod files_save_tests {
    use super::*;

    /// oh-my-term#30: the Files tab save bridge is an Android-only bit on
    /// this crate (iOS has no placement yet — omta degrades to an explicit
    /// toast there). Kept separate from
    /// `mobile_shell_info_advertises_versioned_mobile_capabilities` so the
    /// contract tripwire and this assertion can move independently.
    #[test]
    fn files_save_bit_is_android_only() {
        let info = mobile_shell_info();
        assert_eq!(info.files_save, cfg!(target_os = "android"));
    }
}
