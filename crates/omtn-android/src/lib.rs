//! Oh My Term — Android (Tauri v2).
//!
//! The Tauri app entry point and all `#[tauri::command]` handlers live in this
//! lib crate so that `#[tauri::mobile_entry_point]` generates the JNI symbols
//! into the cdylib that Android loads (`libomtn_android.so`). The `main.rs`
//! binary is only used for desktop/host runs and simply calls `run()`.

use omtn_shell::OmtaUpdateStatus;
#[cfg(any(target_os = "android", target_os = "ios"))]
use std::sync::Mutex;
use tauri::Manager;

#[cfg(any(target_os = "android", target_os = "ios", test))]
#[derive(Clone, Debug)]
struct PendingOAuthCallback {
    callback_url: url::Url,
    provider_id: String,
    state: String,
    purpose: String,
    profile_draft: Option<String>,
    created_at: std::time::Instant,
}

/// How long an in-flight OAuth sign-in may keep the WebView navigation
/// allowance alive. Generous on purpose (provider login pages with MFA can
/// take minutes); the sign-in result itself is bounded server-side.
#[cfg(any(target_os = "android", target_os = "ios", test))]
const PENDING_OAUTH_TTL: std::time::Duration = std::time::Duration::from_secs(600);

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(Default)]
struct PendingOAuthCallbackState(Mutex<Option<PendingOAuthCallback>>);

#[cfg(any(target_os = "android", target_os = "ios", test))]
#[derive(Debug, PartialEq, Eq)]
enum OAuthNavigationAction {
    Allow,
    Block,
    ReturnToApp(url::Url),
}

// The agent harness is DESKTOP-ONLY for now (experimental): mobile builds
// compile none of it — no commands, no state, and the ShellInfo agent bits
// read false (shell_config::mobile_shell_info), which keeps omta from ever
// invoking. The feature stays off in dist-mobile / build_ios_appstore.sh;
// turning it back on is a one-flag change with the surface fully intact.
#[cfg(feature = "agent")]
pub mod agent;
pub mod clipboard;
#[path = "../../omtn-clipboard-access.rs"]
mod clipboard_access;
#[path = "../../omtn-confirm-dialog.rs"]
pub mod confirm_dialog;
pub mod ephemeral_shell;
pub mod error;
pub mod external_url;
pub mod identity;
#[path = "../../omtn_store_update.rs"]
mod omtn_store_update;
pub mod identity_container;
mod identity_dialog;
mod identity_key;
pub mod identity_keystore;
pub mod identity_registry;
#[cfg(target_os = "ios")]
pub mod ios_input_policy;
pub mod oauth_session;
mod local_devices;
mod workspace_profiles;
#[path = "../../omtn_workspace.rs"]
mod omtn_workspace;
#[path = "../../omtn_remote_debug.rs"]
mod omtn_remote_debug;
pub mod onboarding;
#[path = "../../omtn_page_session_core.rs"]
pub mod omtn_page_session_core;
pub mod page_session;
#[cfg(target_os = "ios")]
pub mod page_session_ios;
pub mod proxy_config;
#[cfg(target_os = "android")]
pub mod save_file;
pub mod share;
pub mod shell_config;
pub mod theme;
pub mod uri_scheme;
pub mod vibrate;
mod connections;
#[path = "../../ws_proxy_driver.rs"]
mod ws_proxy_driver;
#[path = "../../ws_proxy_pending.rs"]
mod ws_proxy_pending;
use ws_proxy_driver::{Outbound, ProxyEvents};
pub mod ws_proxy;
#[path = "../../omtn_direct.rs"]
mod omtn_direct;

#[path = "../../omtn_shell.rs"]
mod omtn_shell;
#[path = "../../omtn_media_stream.rs"]
pub mod media_stream;

#[path = "../../omtn_theme.rs"]
mod omtn_theme;

// 连接密钥默认 comment 的设备名兜底（iOS UIDevice.name / Android
// Build.MODEL）——见模块头注释；desktop 分支由 omtn-desktop 同名挂载。
#[path = "../../omtn_device_name.rs"]
mod omtn_device_name;

#[cfg(any(target_os = "android", target_os = "ios", test))]
#[path = "../../omtn-confirm.rs"]
mod omtn_confirm;

#[cfg(feature = "agent")]
#[path = "../../omtn_agent.rs"]
mod omtn_agent;
#[path = "../../omtn_p2p_host.rs"]
mod omtn_p2p_host;
#[cfg(target_os = "ios")]
#[path = "../../omtn_network_path.rs"]
mod omtn_network_path;

// omtn↔omtn E2E peer transfer (gitea #19 Phase 3): the service and the mDNS
// module are shared with omtn-desktop. Mobile-only by construction: the
// desktop arm of `omtn_peer::platform` reads the desktop crate's profile
// registry, which this crate does not have, so a host `cargo check` skips the
// whole tree (same gate as `omtn_confirm`, which the mobile confirm flow uses).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "../../omtn_peer.rs"]
mod peer;
#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "../../omtn_peer_discovery.rs"]
mod peer_discovery;
#[cfg(any(target_os = "android", target_os = "ios"))]
mod peer_mobile_files;

// Native APK download pipeline (our omtd channel only — see the
// `apk-installer` feature docs in Cargo.toml; a Google Play build ships
// without it and omta falls back to the system browser via the
// `installer_apk` shell bit).
#[cfg(all(target_os = "android", feature = "apk-installer"))]
#[path = "../../omtn-installer.rs"]
pub mod installer;

// DownloadsSink placement is shared by two consumers: the APK installer
// pipeline (feature `apk-installer`) and the Files tab save bridge
// (save_file_*, oh-my-term#30) — the latter is core functionality that
// ships in EVERY android build, including the future Play variant whose
// policy only forbids self-update downloads, not user-file saves.
#[cfg(target_os = "android")]
pub mod downloads_sink;

// Google Play Billing bridge (issue #229) — Play store variant only via
// `--features billing` (`make dist-mobile-play`). Compiled unconditionally
// so the pure quota bookkeeping stays host-testable; without the feature
// every entry point is inert (see the module docs).
pub mod billing;

// `test` in the gate: the iOS secret-store's migration state machine (B2-b
// step 8) is objc2-free pure logic that the host test run exercises directly
// (src/storage.rs tests); the platform impls themselves stay cfg'd out.
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub mod storage;

#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) const WEB_BASE_URL_KEY: &str = "web_base_url";
#[cfg(any(target_os = "android", target_os = "ios"))]
const LEGACY_SERVER_URL_KEY: &str = "server_url";

/// The single mobile profile's server root, for the shared peer-transfer
/// service (mobile has no profile registry/window binding).
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn saved_web_base_url() -> Option<String> {
    let web = crate::storage::get_secret(WEB_BASE_URL_KEY).ok().flatten();
    let legacy = crate::storage::get_secret(LEGACY_SERVER_URL_KEY)
        .ok()
        .flatten();
    crate::onboarding::read_saved_web_base_url(web.as_deref(), legacy.as_deref())
}
const BUILTIN_OMTA_PUBKEY_B64: Option<&str> = match option_env!("OMTA_RELEASE_PUBKEY_B64") {
    Some(value) => Some(value),
    None => option_env!("OMT_RELEASE_PUBKEY_B64"),
};
#[cfg(any(target_os = "android", target_os = "ios"))]
const OMTA_UPDATE_CONFIG_KEY: &str = "omta_update_config";
/// gitea#27: the omtn shell's own startup update-check flag ("1"/"0"
/// bytes; absent = the store-build default ON, see shell_config). Only the
/// mobile command pair below reads/writes it — cfg'd like they are so host
/// builds never see a dead constant.
#[cfg(any(target_os = "android", target_os = "ios"))]
const OMTN_STARTUP_CHECK_KEY: &str = "omtn_startup_check_enabled";

/// gitea#14 (parity with omtn-desktop 6e24145): the zero-config omta update
/// channel — the official GitHub releases channel (the `latest/download`
/// alias the release pipeline publishes one signed manifest + bundle per
/// WEB_ASSETS version into). The manifest's `bundle.url` is relative, so
/// this is a *transport* choice only: trust still comes from the builtin
/// release-key pin (validate_update_config's `or(builtin)` fallback), which
/// is unchanged. An explicitly stored manifest URL always wins, so pointing
/// the shell at a self-hosted or mirrored channel (the old
/// `<server>/dist/omta-update.json` shape included) stays a user decision
/// made through the confirm gate, never a default.
#[cfg(any(target_os = "android", target_os = "ios", test))]
const DEFAULT_OMTA_MANIFEST_URL: &str =
    "https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json";

/// The channel a stored manifest URL resolves to: an explicit non-blank URL
/// wins, anything else (absent, blank — a blank submit means "follow the
/// default", never "no channel") is the shell default. Pure and compiled for
/// host tests so `cargo test -p omtn-android` pins the production selection
/// logic instead of a test-only copy.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn effective_manifest_url(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| DEFAULT_OMTA_MANIFEST_URL.to_string())
}

/// Optional, user-editable label appended to the identity pubkey line
/// (`ssh-ed25519 <key> <comment>`). Stored separately from the key so editing
/// it never regenerates the keypair or invalidates existing authorizations.
/// B2-b step 6 (contract b2b §5): the label is stored PER KEY at
/// `identity_comment:<keyId>`; the legacy single-key key below stays the
/// read-side fallback and the storage key for the legacy pem target (empty
/// keyId — see `identity::identity_comment_storage_key`).
#[cfg(any(target_os = "android", target_os = "ios"))]
const IDENTITY_COMMENT_KEY: &str = "identity_comment";
/// Native deadline (seconds) for the omta startup health check. Generous
/// because a cold start must parse ~2.7 MB of omta HTML with 40+ inline
/// scripts (plus V8 bytecode compile) under memory pressure; `omta_ready`
/// normally fires inside the app.js 12s watchdog, but the loader path can run
/// longer. If this fires the active omta is rolled back and the WebView is
/// reloaded at the native level (see `setup`). Also used by the hot-swap
/// watchdog armed from `omta_update_activate_now` — not cfg-gated so the
/// command compiles on non-android host targets (source-contract tests).
const OMTA_HEALTH_CHECK_DEADLINE_SECS: u64 = 30;

/// Read the stored identity comment, if any (non-empty after trim).
#[cfg(any(target_os = "android", target_os = "ios"))]
fn stored_identity_comment() -> Option<String> {
    crate::storage::get_secret(IDENTITY_COMMENT_KEY)
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|s| !s.trim().is_empty())
}

/// The comment of one key: its per-key value, falling back to the legacy
/// single-key comment (read-side migration compat — the migrated key keeps
/// the comment the user set pre-B2-b, and keys created after carry their own
/// or none), falling back to the platform device name. An EMPTY `key_id` is
/// the legacy pem target. The device-name tier only fills a nameless key
/// (fresh install, user never renamed) — an explicit comment always wins —
/// and never reaches storage: the key list, pubkey line and authorized_keys
/// comment all derive it per read.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn stored_identity_comment_for(key_id: &str) -> Option<String> {
    let per_key =
        crate::storage::get_secret(&crate::identity::identity_comment_storage_key(key_id))
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok());
    crate::identity::resolve_identity_comment(per_key, stored_identity_comment())
        .or_else(omtn_device_name::device_display_name)
}

/// Append the target key's comment to a canonical pubkey line when set.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn with_identity_comment_for(key_id: &str, base: String) -> String {
    match stored_identity_comment_for(key_id) {
        Some(comment) => format!("{base} {comment}"),
        None => base,
    }
}

/// Contract b2b §5: every registry mutation that can move the effective
/// identity (default switch, key removal, reset, replace-import — and the
/// lifecycle commands, whose keys may be the implicit lone default) must
/// invalidate the legacy single-key fingerprint cache. The readers compute
/// live from the registry now; the cache stays a legacy-surface artifact that
/// must never hold a stale fingerprint.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn invalidate_identity_fingerprint_cache() {
    if let Err(e) = crate::storage::remove_secret("identity_fingerprint") {
        tracing::warn!("identity: fingerprint cache invalidation failed: {e}");
    }
}

fn mobile_shell_init_script() -> String {
    let shell_info = serde_json::to_string(&crate::shell_config::mobile_shell_info())
        .expect("mobile shell info json");
    format!(
        "window.__omtMobileMode = true; \
        window.__OMT_SHELL_INVOKE__ = (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') \
            ? window.__TAURI__.core.invoke.bind(window.__TAURI__.core) : null; \
        window.__OMT_SHELL__ = {shell_info};"
    )
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn cached_web_base_url(web_base_url: Option<&[u8]>, allow_dev_http: bool) -> Option<String> {
    let saved = web_base_url.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())?;
    crate::shell_config::cached_startup_url(Some(&saved), allow_dev_http)
}

// gitea #10 crash forensics: the launch-crash family ends in a DOUBLE
// panic (abort), and the .ips only shows the second-hand abort stack — the
// first panic's location (the actual defect site) is lost. This recorder
// persists the FIRST panic's location, payload and backtrace to
// <container>/Library/Application Support/com.ohmyterm.mobile/first-panic.log
// before the standard hook runs. Writes are best-effort and never touch
// tracing or tauri state (both may be mid-panic); the second hook
// invocation must not overwrite the first.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn install_first_panic_recorder() {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    static FIRST: AtomicBool = AtomicBool::new(false);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !FIRST.swap(true, Ordering::SeqCst) {
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".into());
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "<unknown>".into());
            // iOS container: HOME is the app data container root. The app
            // data dir naming matches tauri's identifier-based path.
            let target = std::env::var_os("HOME")
                .map(|h| {
                    std::path::PathBuf::from(h)
                        .join("Library/Application Support/com.ohmyterm.mobile")
                        .join("first-panic.log")
                });
            if let Some(path) = target {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let body = format!(
                    "first panic at {location}\npayload: {payload}\nbacktrace:\n{}\n",
                    std::backtrace::Backtrace::force_capture()
                );
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                {
                    let _ = f.write_all(body.as_bytes());
                }
            }
        }
        prev(info);
    }));
}

// Shell-side witness for WebContent process terminations (gitea #10):
// append-only <app-data>/reload-diag.log, capped at ~200 lines. Runs on a
// worker thread from the terminate callback; every failure is best-effort.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn write_terminate_witness(dir: Option<&std::path::Path>, label: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = dir.ok_or_else(|| std::io::Error::other("no app data dir"))?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("{secs} webview={label} terminated\n");
    let path = dir.join("reload-diag.log");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    f.write_all(line.as_bytes())?;
    if std::fs::metadata(&path)?.len() > 16 * 1024 {
        let content = std::fs::read_to_string(&path)?;
        let keep: Vec<&str> = content.lines().rev().take(200).collect();
        std::fs::write(&path, keep.iter().rev().fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        }))?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    install_first_panic_recorder();

    let builder = tauri::Builder::default()
        .append_invoke_initialization_script(mobile_shell_init_script())
        .manage(crate::media_stream::MediaStreamState::default())
        .register_asynchronous_uri_scheme_protocol("omt-media", crate::media_stream::handle_protocol)
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                webview
                    .app_handle()
                    .state::<crate::media_stream::MediaStreamState>()
                    .0
                    .close_owner(webview.label());
            }
            if webview.label() == "main" && matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                connections::close_all_connections();
            }
        })
        // Native dialogs (system AlertDialog): the agent secret store's
        // confirmation runs here instead of navigating to the confirm page —
        // a system dialog cannot be clicked by page JS (the #178 gesture
        // property survives) and the invoking page is not destroyed.
        .plugin(tauri_plugin_dialog::init())
        // Rust-side open_url for the iOS arm of open_external_url (Google
        // plan B hands the authorize URL to the system browser). No
        // capability grant: the webview keeps using the shell command.
        .plugin(tauri_plugin_opener::init());
    #[cfg(feature = "agent")]
    let builder = builder.manage(crate::agent::AgentState::default());
    #[cfg(all(target_os = "android", feature = "apk-installer"))]
    let builder = builder.manage(crate::installer::InstallerState::default());
    // Files tab save bridge — core functionality, compiled unconditionally
    // (the apk-installer pipeline is the release-channel one; see
    // docs/plans/mobile-file-save.md in the release repo).
    #[cfg(target_os = "android")]
    let builder = builder.manage(crate::save_file::SaveFileState::default());
    let builder = builder.manage(omtn_p2p_host::HostState::new());
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder
        .manage(peer::PeerState::default())
        .plugin(tauri_plugin_barcode_scanner::init());
    // gitea #10: when iOS kills the WKWebView content process (memory
    // pressure), the user sees the terminal "refresh out of nowhere" — the
    // reload itself is tauri-runtime-wry's DEFAULT handler for this event
    // (try_borrow on the windows table, webview.reload()). We install a
    // custom handler to add the shell-side WITNESS (append-only
    // <app-data>/reload-diag.log, capped at ~200 lines — it survives both
    // the process death and the reload; the page-side localStorage ring
    // lives in web/src/js/reload_diag.js). A custom handler REPLACES the
    // default, so the recovery reload must happen here — but NEVER
    // synchronously: this wry delegate callback runs on the MAIN thread,
    // and tauri's run_on_main_thread()/dispatcher EXECUTE IMMEDIATELY when
    // already on the main thread (tauri-runtime-wry send_user_message), so
    // any direct reload() here re-enters the terminate/launch callstack.
    // During launch (billing's synchronous StoreKit init in setup delivers
    // the pending termination inside didFinishLaunching) that re-entry hit
    // tauri-runtime-wry's windows.0.borrow() on the reload path — the
    // 4.3.16 launch-crash family; the DEFAULT handler's try_borrow is why
    // 4.2.35 never crashed here. Moving to a WORKER thread makes the same
    // reload() call queue through the event-loop proxy (CFRunLoopWakeUp)
    // and run on a later tick, after this stack has fully unwound.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let builder = builder.on_web_content_process_terminate(|webview| {
        tracing::warn!("omtn: WebContent process terminated");
        if webview.label() == "main" {
            connections::close_all_connections();
        }
        let dir = webview.app_handle().path().app_data_dir().ok();
        let label = webview.label().to_string();
        let webview = webview.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(error) = write_terminate_witness(dir.as_deref(), &label) {
                tracing::debug!("omtn: reload-diag witness write failed: {error}");
            }
            // From this worker thread the reload request is QUEUED to the
            // main event loop (never executed inline), so the recovery runs
            // after the current delegate/setup callstack has returned.
            if let Err(error) = webview.reload() {
                tracing::error!(
                    "omtn: recovery reload after content-process termination failed: {error}"
                );
            }
        });
    });
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder.manage(PendingOAuthCallbackState::default()).plugin(
        tauri::plugin::Builder::<tauri::Wry>::new("trusted-oauth-callback")
            .on_navigation(|webview, url| {
                let state = webview.app_handle().state::<PendingOAuthCallbackState>();
                let mut pending = state.0.lock().expect("OAuth callback mutex poisoned");
                if let Some(id) = pending.as_ref().and_then(|p| p.profile_draft.as_deref()) {
                    if !PROFILE_DRAFT.lock().unwrap().as_ref().is_some_and(|draft| draft.0 == id) {
                        *pending = None;
                    }
                }
                let (resolution, consume) = resolve_webview_navigation(url, pending.as_ref());
                if consume {
                    *pending = None;
                }
                match resolution {
                    NavigationResolution::ReturnToApp(local_url) => {
                        drop(pending);
                        if let Err(error) = webview.navigate(local_url) {
                            tracing::error!("failed to return from OAuth callback: {error}");
                        }
                        false
                    }
                    NavigationResolution::Reject => {
                        // Either an OAuth-invalid callback shape or the N7
                        // local-content guard; pending (if any) is spent.
                        drop(pending);
                        tracing::warn!("blocked WebView navigation: {url}");
                        false
                    }
                    NavigationResolution::Proceed => true,
                }
            })
            .build(),
    );
    // iPad 输入策略的导航层（codex v3）：on_page_load(Started)（wry 映射
    // didCommitNavigation，仅主框架）只做两件事——递增文档代次使在途的
    // 旧策略请求失效，记一行导航日志。不再按 URL 设置任何手势：壳内主
    // 文档由 loader document.write 注入，URL 与内容脱钩（nav-trace 实测），
    // 手势策略只由 omta_load_entry 的内容信号驱动。
    #[cfg(target_os = "ios")]
    let builder = builder.plugin(
        tauri::plugin::Builder::<tauri::Wry>::new("ios-scroll-policy")
            .on_page_load(|webview, payload| {
                use std::sync::atomic::Ordering;
                if webview.label() != "main" {
                    return;
                }
                if matches!(
                    payload.event(),
                    tauri::webview::PageLoadEvent::Finished
                ) {
                    // P1 re-apply (codex post-A1): the entry-time policy runs
                    // BEFORE the loader document.writes the real content, and
                    // WebKit may reset zoom-capable state when the new
                    // document commits. Re-run the (idempotent) policy after
                    // the page finishes so the root-pinch disable is verified
                    // against the final recognizer state.
                    let app = webview.app_handle().clone();
                    let url = payload.url().to_string();
                    let doc_gen = ios_scroll_policy::DOC_GEN.load(Ordering::SeqCst);
                    tauri::async_runtime::spawn(async move {
                        apply_ios_input_policy(
                            &app,
                            false,
                            "page-finished",
                            &url,
                            None,
                            doc_gen,
                        )
                        .await;
                    });
                    return;
                }
                if !matches!(
                    payload.event(),
                    tauri::webview::PageLoadEvent::Started
                ) {
                    return;
                }
                let doc_gen = ios_scroll_policy::DOC_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                let url = payload.url().to_string();
                tracing::info!(
                    "ios-scroll-policy: main document commit gen={doc_gen} url={url}"
                );
            })
            .build(),
    );
    // Plugin setup runs during Builder::build, before configured WebViews
    // are created. App setup runs afterwards: seeding an upgraded bundle there
    // lets the loader invoke omta_load_entry before its managed state exists.
    let builder = builder.plugin(
        tauri::plugin::Builder::<tauri::Wry>::new("omta-runtime")
            .setup(|app, _api| {
                let app_data_dir = app.path().app_data_dir()?;
                #[cfg(any(target_os = "android", target_os = "ios"))]
                peer::set_data_root(app_data_dir.clone());
                // iOS 的 UIDevice 是 MainThreadOnly：趁 setup 还在主线程
                // 把设备名解析进缓存（identity 的 comment 兜底都在工作
                // 线程读它）。Android 分支是普通惰性求值，这里是无害空转。
                omtn_device_name::prime_from_main_thread();
                // Init the tracing subscriber here (not at run() start) so the
                // `debug_load_logging` flag file can select DEBUG vs INFO — it
                // lives in app_data_dir, which is only available now. Default INFO;
                // create the flag file and restart to enable verbose load/health-
                // check logs. Pre-setup logs are negligible. try_init tolerates a
                // double-init (e.g. under some test harnesses).
                let verbose_load_logging = omtn_shell::debug_load_logging_enabled(&app_data_dir);
                let log_max = if verbose_load_logging {
                    tracing::Level::DEBUG
                } else {
                    tracing::Level::INFO
                };
                let _ = tracing_subscriber::fmt().with_max_level(log_max).try_init();
                if verbose_load_logging {
                    tracing::info!("omtn: verbose load logging enabled (flag file present)");
                }
                // Load the APK-bundled web bundle so OmtaRuntime can seed active/
                // from it on adopt (issue #100: otherwise active/ stays missing and
                // OTA rollbacks have no on-disk target). Falls back to the embedded
                // terminal.html if the asset is unreadable.
                #[cfg(any(target_os = "android", target_os = "ios"))]
                let bundle_bytes: Option<Vec<u8>> =
                    match crate::storage::read_asset("web-bundle/bundle.bin") {
                        Ok(bytes) => Some(bytes),
                        Err(error) => {
                            tracing::warn!(
                                error = ?error,
                                "omtn: bundled web asset unreadable; using embedded fallback"
                            );
                            None
                        }
                    };
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let bundle_bytes: Option<Vec<u8>> = None;
                // Boot-time pending activation uses the SAME effective-pin
                // read as the hot-swap command (builtin fallback included):
                // a builtin-only install that downloaded with the embedded
                // release key would otherwise reactivate on restart with no
                // pin and quarantine a legitimately signed bundle (issue
                // #184 N1; codex round-3 P1-1).
                if let (Some(dev_hash), Some(bytes)) = (
                    option_env!("OMTN_DEV_BUNDLE_SHA256"),
                    bundle_bytes.as_deref(),
                ) {
                    match sync_dev_bundled_omta(&app_data_dir, dev_hash, bytes) {
                        Ok(true) => tracing::info!(
                            dev_hash,
                            "omtn: refreshed web/active from updated dev APK bundle"
                        ),
                        Ok(false) => {}
                        Err(error) => tracing::warn!(
                            error = %error,
                            "omtn: failed to refresh dev APK bundle into web/active"
                        ),
                    }
                }
                let pinned_pubkey_b64 = read_effective_activation_pin();
                let runtime = omtn_shell::OmtaRuntime::initialize(
                    &app_data_dir,
                    crate::shell_config::bundled_omta_version(),
                    bundle_bytes.as_deref(),
                    pinned_pubkey_b64.as_deref(),
                )
                .map_err(std::io::Error::other)?;
                app.manage(runtime);
                Ok(())
            })
            .build(),
    );
    let builder = builder
        .manage(std::sync::Arc::new(crate::page_session::PageSessionState::new()))
        .setup(|_app| {
            crate::page_session::init_global(
                _app.handle().clone(),
                _app.state::<std::sync::Arc<crate::page_session::PageSessionState>>()
                    .inner()
                    .clone(),
            );
            #[cfg(target_os = "ios")]
            omtn_network_path::start(_app.handle());
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let app = _app;
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let app_data_dir = app.path().app_data_dir()?;
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                // Native omta health-check watchdog (shared impl in
                // omtn_shell::spawn_omta_health_watchdog). The loader injects
                // the ~2.7 MB omta via `document.write`; under cold-start +
                // OTA swap conditions the parser can hang before
                // DOMContentLoaded, so the app.js 12s watchdog (5776e96c) never
                // schedules and the screen stays permanently white until the
                // next app restart. Arm while a health check is in progress
                // (OTA swap, or A2 re-verify of a previously-failed bundle) OR
                // active/ is missing (corruption the seed path didn't cover) —
                // hence include_missing_active=true (desktop passes false:
                // never-OTA desktop users have no active/ by design).
                let active_dir = app_data_dir.join("web/active");
                // gitea #10 forensics: the watchdog lifecycle + every shell
                // navigation land in the same reload-diag.log the terminate
                // witness uses, so device pulls and the remote-debug
                // `reload_diag_read` command see one merged timeline.
                omtn_shell::set_diag_log_path(Some(app_data_dir.join("reload-diag.log")));
                let needs_watchdog = app
                    .state::<omtn_shell::OmtaRuntime>()
                    .is_health_check()
                    .unwrap_or(false)
                    || !active_dir.exists();
                if needs_watchdog {
                    let runtime = app.state::<omtn_shell::OmtaRuntime>().inner().clone();
                    let app_handle = app.handle().clone();
                    let window_generation = runtime.current_generation().unwrap_or(0);
                    // include_missing_active: mobile STARTUP passes FALSE on
                    // BOTH platforms (gitea #10, iOS fix f0bf946 + the Android
                    // field report of 2026-10-31): a missing active/ is the
                    // LEGAL steady state for every install that never OTA'd
                    // (direct-install users — the bundled version equals the
                    // recorded one, so adopt never seeds active/), and the
                    // page then serves from the embedded fallback. Reloading
                    // cannot recreate active/ (seed only runs at process
                    // start), so arming on the missing dir was a 30s bomb
                    // that force-navigated the page once while the user was
                    // already working — with beforeunload armed that surfaced
                    // as the "Leave this site?" system dialog. HealthCheck
                    // windows (the is_health_check arm above) are unaffected
                    // — mark_failed's rollback path still reloads.
                    let include_missing_active = false;
                    omtn_shell::spawn_omta_health_watchdog(
                        &runtime,
                        crate::shell_config::bundled_omta_version(),
                        window_generation,
                        OMTA_HEALTH_CHECK_DEADLINE_SECS,
                        include_missing_active,
                        move || {
                            omtn_shell::diag_log("nav", "reason=watchdog_rollback target=current");
                            if let Some(window) = app_handle.get_webview_window("main") {
                                if let Ok(url) = window.url() {
                                    let _ = window.navigate(url);
                                }
                            }
                        },
                    );
                }
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                if let Err(e) = crate::storage::init() {
                    tracing::error!("storage init failed: {e}");
                }
                // ios-scroll-policy 基础配置（codex v3）：全页面一致的
                // 原生入口恢复（scrollEnabled=true + bounces=true，wry
                // 默认 bounces=false 需覆盖）；启动 URL 固定 terminal
                // （tauri.conf.json），loader 首次 omta_load_entry 按实际
                // 注入内容应用 pinch 策略。
                #[cfg(target_os = "ios")]
                {
                    use std::sync::atomic::Ordering;
                    let doc_gen = ios_scroll_policy::DOC_GEN.load(Ordering::SeqCst);
                    let app_handle = app.handle().clone();
                    // Root-pinch guard (codex pinch hard-truth, 4.3.36):
                    // install BEFORE any content loads — the guard's dynamic
                    // failure dependency is the only mechanism that survives
                    // WebKit recreating/re-enabling its recognizer.
                    if let Some(window) = app_handle.get_webview_window("main") {
                        let dispatched = window.with_webview(|wv| unsafe {
                            use objc2::runtime::AnyObject;
                            let wk = &*(wv.inner() as *const AnyObject);
                            let scroll_view: objc2::rc::Retained<AnyObject> =
                                objc2::msg_send![wk, scrollView];
                            ios_input_policy::install_root_pinch_guard(&scroll_view);
                        });
                        if let Err(e) = dispatched {
                            tracing::error!("ios_input_policy: guard dispatch failed: {e}");
                        }
                    }
                    tauri::async_runtime::spawn(async move {
                        apply_ios_input_policy(
                            &app_handle,
                            false,
                            "setup",
                            "terminal.html",
                            None,
                            doc_gen,
                        )
                        .await;
                    });
                }
                #[cfg(all(target_os = "android", feature = "apk-installer"))]
                if let Err(e) = crate::downloads_sink::init() {
                    tracing::error!("downloads sink init failed: {e}");
                }
                // Billing background refresh and store queries disabled across all builds.
                match app.path().app_data_dir() {
                    Ok(data_dir) => {
                        let pem_path = data_dir.join("identity.pem");
                        // codex r3-n P1: run the deferred key-file cleanups
                        // recorded when a previous directory sync stayed
                        // unconfirmed — codex r4 P1: it runs BEFORE the
                        // migration check but only acts after its own full
                        // confirmation pass (registry file present + valid +
                        // every registered key file readable + both directory
                        // syncs confirmed). codex r5 P1: the pass validates
                        // the whole mobile-shell registry INCLUDING the
                        // additive fields (retirement evidence + key retire
                        // todo), every todo names a concrete file instance,
                        // and a corrupt field stops the cleanup. Order still
                        // matters in one direction: a missing or corrupt
                        // registry authorizes nothing — the rebuilt-from-pem
                        // table carries no todos, so the rescue key survives
                        // any number of boots.
                        crate::identity_keystore::process_retire_todo(&data_dir);
                        // B2-b: migrate the legacy pem into the keystore
                        // BEFORE any auto-generation path (contract b2b §4);
                        // idempotent — failures log and leave the现状, the
                        // legacy single-key flow below keeps the shell alive.
                        match crate::identity_keystore::migrate_legacy_identity_pem(
                            &data_dir, &pem_path,
                        ) {
                            Ok(crate::identity_keystore::MigrationOutcome::Migrated { key_id }) => {
                                tracing::info!("identity: legacy pem migrated, keyId={key_id}");
                            }
                            Ok(crate::identity_keystore::MigrationOutcome::AlreadyMigrated) => {
                                // issue #16 W5-09: the migration ran in an
                                // EARLIER session (this hook runs once per
                                // process start) — the keystore has carried
                                // the identity across a restart, so the
                                // plaintext pem is retired once the keystore
                                // proves it holds the key. The migration
                                // session itself keeps it (contract b2b §4.5
                                // rollback anchor).
                                match crate::identity_keystore::retire_legacy_identity_pem(
                                    &data_dir, &pem_path,
                                ) {
                                    Ok(crate::identity_keystore::RetirementOutcome::Removed) => {
                                        tracing::info!("identity: legacy identity.pem retired");
                                    }
                                    Ok(crate::identity_keystore::RetirementOutcome::Kept(why)) => {
                                        tracing::debug!(
                                            "identity: legacy identity.pem kept: {why}"
                                        );
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        tracing::warn!("identity: legacy identity.pem kept: {e}")
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::error!("identity: keystore migration failed: {e}")
                            }
                        }
                        // B2-b step 6: once the registry holds keys the
                        // identity lives THERE — identity.pem is never
                        // written again (contract b2b §4.5) and is retired
                        // by the next boot once the keystore proves it holds
                        // the key (issue #16 W5-09), so a fresh key generated
                        // through the registry never diverges from it either). The legacy bootstrap (generate the pem +
                        // cache its fingerprint) runs only for the
                        // empty-registry state; in the registry state the
                        // cache holds the DEFAULT key's fingerprint (legacy
                        // hex format) computed from the registry's public
                        // data — no private key load, no unlock.
                        match crate::identity::registry_default_fingerprint(&data_dir) {
                            Ok(Some(fp)) => {
                                if let Err(e) = crate::storage::set_secret(
                                    "identity_fingerprint",
                                    fp.as_bytes(),
                                ) {
                                    tracing::error!("identity: store fingerprint failed: {e}");
                                } else {
                                    tracing::info!("identity: registry default, fingerprint={fp}");
                                }
                            }
                            Ok(None) => match crate::identity::load_or_generate(&pem_path) {
                                Ok(id) => {
                                    let fp = id.fingerprint();
                                    if let Err(e) = crate::storage::set_secret(
                                        "identity_fingerprint",
                                        fp.as_bytes(),
                                    ) {
                                        tracing::error!("identity: store fingerprint failed: {e}");
                                    } else {
                                        tracing::info!("identity: loaded, fingerprint={fp}");
                                    }
                                }
                                Err(e) => {
                                    tracing::error!("identity load_or_generate failed: {e}")
                                }
                            },
                            Err(e) => {
                                tracing::error!("identity: registry read failed: {e}")
                            }
                        }
                    }
                    Err(e) => tracing::error!("identity: app_data_dir failed: {e}"),
                }
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                // One-shot idempotent cleanup of retired pre-v5.2.0 Device Network secrets.
                let _ = crate::storage::remove_secret("local_device_networks");
            }
            Ok(())
        })
        .invoke_handler(crate::connections::wrap_invoke_handler(tauri::generate_handler![
            ping,
            omta_load_entry,
            reload_diag_read,
            omta_update_get_config,
            omta_update_set_config,
            omta_update_check,
            omta_update_version,
            omta_update_probe,
            omta_update_channel_validate,
            omta_update_activate_now,
            omta_update_get_status,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            omtn_update_check_settings,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            omtn_update_check_set,
            omtn_store_update_check,
            omta_ready,
            omtn_set_theme,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            storage_set,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            storage_get,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            storage_remove,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            storage_consume_notice,
            identity_get_pubkey,
            identity_fingerprint,
            identity_key_registry,
            unlock_identity,
            get_identity_key_info,
            identity_device_binding_set,
            identity_device_binding_clear,
            identity_default_key_set,
            identity_key_generate,
            identity_key_import,
            identity_key_remove,
            identity_key_set_comment,
            identity_key_set_protection,
            get_identity_pubkey_ssh,
            sign_with_identity,
            reset_identity,
            set_identity_comment,
            export_identity_private_jwk,
            import_identity_private_jwk,
            local_devices::local_direct_device_list,
            local_devices::local_direct_device_add,
            local_devices::local_direct_device_update,
            local_devices::local_direct_device_probe,
            local_devices::local_direct_device_remove,
            local_devices::tailscale_probe_derp,
            local_devices::tailscale_parse_derp_map,
            local_devices::tailscale_local_peers,
            onboarding_is_complete,
            onboarding_validate_server_url,
            onboarding_get_server_url,
            onboarding_get_pending_server_url,
            mobile_profile_finish,
            workspace_profiles::profile_workspace_list,
            workspace_profiles::mobile_profile_restore_legacy_auth,
            workspace_profiles::profile_workspace_request,
            workspace_profiles::mobile_profile_rename,
            workspace_profiles::mobile_profile_remove,
            workspace_profiles::mobile_profile_open_admin,
            workspace_profiles::mobile_profile_admin_request,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            native_confirm_lookup,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            native_confirm_resolve,
            omtn_reconfigure,
            omtn_remote_debug::remote_debug_direct_start,
            omtn_remote_debug::remote_debug_direct_stop,
            omtn_remote_debug::remote_debug_direct_send,
            omtn_remote_debug::remote_debug_direct_extend,
            open_admin_window,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            prepare_oauth_callback,
            write_debug_log,
            crate::external_url::open_external_url,
            crate::oauth_session::open_oauth_session,
            crate::oauth_session::android_oauth_dev,
            crate::share::share_text,
            crate::clipboard::clipboard_write_text,
            crate::clipboard::clipboard_read_text,
            crate::vibrate::vibrate,
            crate::ws_proxy::ws_proxy_open,
            crate::ws_proxy::ws_proxy_send,
            crate::ws_proxy::ws_proxy_detach_session,
            crate::ws_proxy::ws_proxy_close,
            // omtn↔omtn peer transfer (gitea #19 Phase 3)
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_service_start,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_service_stop,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_local_info,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_discovery_set,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_paired_list,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_connect,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_connect_paired,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_file_receive_set,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_saved_file_open,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_disconnect,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_send_text,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_send_file,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_unpair,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            peer::peer_refresh_cert,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            crate::proxy_config::proxy_config_get,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            crate::proxy_config::proxy_config_set,
            #[cfg(all(target_os = "android", feature = "apk-installer"))]
            crate::installer::installer_metainfo_verify,
            #[cfg(all(target_os = "android", feature = "apk-installer"))]
            crate::installer::installer_download_start,
            #[cfg(all(target_os = "android", feature = "apk-installer"))]
            crate::installer::installer_download_save,
            #[cfg(all(target_os = "android", feature = "apk-installer"))]
            crate::installer::installer_download_cancel,
            // Files tab save bridge (oh-my-term#30) — Android placement via
            // DownloadsSink; see crates/omtn-android/src/save_file.rs.
            #[cfg(target_os = "android")]
            crate::save_file::save_file_begin,
            #[cfg(target_os = "android")]
            crate::save_file::save_file_write,
            #[cfg(target_os = "android")]
            crate::save_file::save_file_commit,
            #[cfg(target_os = "android")]
            crate::save_file::save_file_abort,
            #[cfg(target_os = "android")]
            crate::save_file::save_file_open,
            #[cfg(target_os = "android")]
            crate::save_file::save_file_reveal,
            #[cfg(target_os = "android")]
            crate::save_file::save_file_exists,
            // Billing Tauri commands disabled across all builds.
            omtn_p2p_host::p2p_start,
            omtn_p2p_host::p2p_signal_in,
            omtn_p2p_host::p2p_send,
            omtn_p2p_host::p2p_check_path,
            omtn_p2p_host::p2p_close,
            crate::ephemeral_shell::ephemeral_shell_open,
            crate::ephemeral_shell::ephemeral_shell_input,
            crate::ephemeral_shell::ephemeral_shell_resize,
            crate::ephemeral_shell::ephemeral_shell_close,
            crate::page_session::page_session_open,
            crate::page_session::page_session_set_bounds,
            crate::page_session::page_session_navigate,
            crate::page_session::page_session_reload,
            crate::page_session::page_session_history,
            crate::page_session::page_session_set_yolo,
            crate::page_session::page_session_set_rules,
            crate::page_session::page_session_inject_script,
            crate::page_session::page_session_eject_script,
            crate::page_session::page_session_list_scripts,
            crate::page_session::page_session_action,
            crate::page_session::page_session_close,
            crate::page_session::page_session_list,
            crate::page_session::page_session_downloads,
            crate::page_session::page_session_read_download,
            crate::page_session::page_session_upload_file,
            crate::media_stream::media_stream_open,
            crate::media_stream::media_stream_respond,
            crate::media_stream::media_stream_close,
            // Desktop-only experimental harness (feature `agent`): mobile
            // builds compile none of these commands; omta gates on the
            // ShellInfo agent bits, which read false without the feature.
            #[cfg(feature = "agent")]
            crate::agent::agent_secret_set,
            #[cfg(feature = "agent")]
            crate::agent::agent_secret_remove,
            #[cfg(feature = "agent")]
            crate::agent::agent_secret_list,
            #[cfg(feature = "agent")]
            crate::agent::agent_secret_status,
            #[cfg(feature = "agent")]
            crate::agent::agent_http_fetch,
            #[cfg(feature = "agent")]
            crate::agent::agent_http_cancel,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_grant_add,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_grant_list,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_grant_remove,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_read,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_write,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_list,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_glob,
            #[cfg(feature = "agent")]
            crate::agent::agent_fs_delete,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_registry_add,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_registry_list,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_registry_remove,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_spawn,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_send,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_close,
            #[cfg(feature = "agent")]
            crate::agent::agent_mcp_list,
        ]));

    #[cfg(target_os = "android")]
    {
        // tao's Android EventLoop::run calls std::process::exit(code) (libc::exit)
        // immediately after LoopDestroyed, which runs __cxa_finalize and destroys
        // libhwui's static CommonPool mutex while hwuiTask worker threads are
        // still parked on it — aborting with bionic FORTIFY SIGABRT when
        // MainActivity.onDestroy() tears down the event loop.
        //
        // Use App::run_return so Tauri's RunEvent::Exit and cleanup_before_exit()
        // finish normally, then terminate via POSIX _exit(code) without running
        // C++ global destructors underneath live Android framework threads.
        let app = builder
            .build(tauri::generate_context!())
            .expect("error while building tauri application");
        let exit_code = app.run_return(|_, _| {});
        exit_android_process_without_atexit(exit_code);
    }

    #[cfg(not(target_os = "android"))]
    builder
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[allow(dead_code)]
fn sync_dev_bundled_omta(
    app_data_dir: &std::path::Path,
    dev_hash: &str,
    bundle_bytes: &[u8],
) -> std::result::Result<bool, String> {
    let web_root = app_data_dir.join("web");
    let stamp_path = web_root.join(".dev_bundle_sha256");
    let active_index = web_root.join("active/terminal.html");
    if active_index.exists()
        && std::fs::read_to_string(&stamp_path)
            .ok()
            .is_some_and(|s| s.trim() == dev_hash)
    {
        return Ok(false);
    }
    for name in ["active", "pending", "previous", "previous_old"] {
        let dir = web_root.join(name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("remove {name}: {e}"))?;
        }
    }
    let state_path = web_root.join("state.json");
    if state_path.exists() {
        std::fs::remove_file(&state_path).map_err(|e| format!("remove state.json: {e}"))?;
    }
    let store = omta_updater::Store::new(&web_root);
    let mut state = omta_updater::State::new("0.0.0", 0);
    omta_updater::seed_from_bundle_if_needed(
        &store,
        &mut state,
        crate::shell_config::bundled_omta_version(),
        bundle_bytes,
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(&stamp_path, dev_hash).map_err(|e| format!("write dev stamp: {e}"))?;
    Ok(true)
}

#[cfg(target_os = "android")]
fn exit_android_process_without_atexit(exit_code: i32) -> ! {
    extern "C" {
        fn _exit(status: std::ffi::c_int) -> !;
    }
    // SAFETY: POSIX `_exit` is async-signal-safe and exits the process group
    // directly with `exit_code`, skipping `__cxa_finalize` / `atexit` handlers
    // that race with Android's live `hwuiTask` threads.
    unsafe { _exit(exit_code as std::ffi::c_int) }
}

#[tauri::command]
fn ping() -> &'static str {
    "pong"
}

/// Apply the current omta palette to the native shell surfaces when the
/// platform exposes that mechanism. The command is optional and has no
/// persistence or scheduling responsibility; omta remains the source of the
/// palette and can continue without this command on older omtn builds.
#[tauri::command]
async fn omtn_set_theme(
    window: tauri::WebviewWindow,
    dark: bool,
    background: String,
    foreground: String,
    accent: String,
) -> Result<(), String> {
    // The mobile implementations use the process' current Activity rather
    // than Tauri's unsupported mobile WebviewWindow color APIs. Keep the
    // window in the command signature so Tauri scopes this invocation to the
    // calling webview, then deliberately consume it on every target.
    let theme = omtn_theme::ThemeRequest::parse(dark, &background, &foreground, &accent)?;
    crate::theme::apply_native_theme(&window, theme).await
}

/// Local origin of the embedded omta pages on THIS platform: wry registers
/// the custom scheme as `http://tauri.localhost` on Android but
/// `tauri://localhost` on iOS. Navigating to the wrong one loads nothing
/// (the platform has no handler for it) — the admin window, the onboarding
/// edit flow and the OAuth return all go through here so the origin always
/// matches the boot URL.
fn local_omta_origin() -> &'static str {
    if cfg!(target_os = "ios") {
        "tauri://localhost"
    } else {
        "http://tauri.localhost"
    }
}

// iPad 触控板/捏合输入策略（codex v3 定案，2026-11-12 真机三轮未解后重定）。
// 真机实测事实：wheel 事件能到达页面 JS，但 WKWebView 的 UIKit 滚动仲裁不
// 会把小幅连续 wheel 交给内层滚动容器；双指捏合走根 scrollView 的
// pinch-to-zoom。前两轮「scrollEnabled 按页面切换」方案已被 codex v3 证
// 伪（关闭根滚动没有建立绕过 UIKit 的直通通道，反而改变了手势候选）。
//
// 现行策略：
// - 滚动：恢复原生入口（scrollEnabled=true + bounces=true，全页面一致），
//   页面侧根 overscroll-behavior 回 auto（WebKit #258016 家族：根 none 会
//   被解读为「页面取消默认滚动」连内层 overflow 一起堵死），小幅 wheel 由
//   omta 的 JS 接管层直接滚命中容器（web/src/js/ios_trackpad_input.js，
//   从首个可取消事件同步 preventDefault）。
// - 捏合：terminal 内容生效时禁用根 scrollView 的 pinchGestureRecognizer
//   与 bouncesZoom（viewport 缩放的正主，Apple 明确 pinch recognizer 识别
//   触控板 transform 事件）；admin/onboarding 恢复原生捏合。
// - 内容信号源：omta_load_entry 的 entry（壳供出的主文档内容，唯一与
//   document.write 注入同步的信号）；导航回调只递增文档代次使在途旧请求
//   失效。竞态防护：LOAD_SEQ（新请求失效旧请求）+ DOC_GEN（主文档新提交
//   失效旧代次），主线程执行 setter 时复检。
// - 全程 oneshot 回读实际执行结果与手势读回值，记
//   <app-data>/ios-scroll-policy.log（stderr 在 sim/xcodebuild 下抓不到）。
#[cfg(target_os = "ios")]
mod ios_scroll_policy {
    use std::sync::atomic::AtomicU64;

    /// 主文档提交代次：on_page_load(Started) 递增；策略请求携带发起时的
    /// 值，主线程执行前复检。
    pub static DOC_GEN: AtomicU64 = AtomicU64::new(0);
    /// omta_load_entry 请求序号：新请求使旧请求的策略设置失效。
    pub static LOAD_SEQ: AtomicU64 = AtomicU64::new(0);

    /// entry（omta_load_entry 参数）→ terminal 输入形态。只有 terminal
    /// html 的内容形态需要禁根 pinch（页面 meta 已锁缩放，此处直接关掉
    /// 识别器兜底）。index.html 是路由页，归普通形态。
    pub fn is_terminal_entry(entry: &str) -> bool {
        entry.rsplit('/').next() == Some("terminal.html")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_terminal_entry_is_terminal_input() {
            assert!(is_terminal_entry("terminal.html"));
            assert!(is_terminal_entry("sub/dir/terminal.html"));
            assert!(!is_terminal_entry("index.html"));
            assert!(!is_terminal_entry("onboarding.html"));
            assert!(!is_terminal_entry("admin.html"));
            assert!(!is_terminal_entry("trusted-devices.html"));
        }
    }
}

/// 派发输入策略到主线程并在执行完成后回读结果。`terminal` 选中 terminal
/// 内容形态（禁根 pinch+bouncesZoom）；基础配置（scrollEnabled=true +
/// bounces=true）全页面一致恢复（codex v3）。`source`/`subject` 只用于日
/// 志；`load_seq`/`doc_gen` 在闭包内主线程复检，过期即跳过——派发成功不等
/// 于执行成功，两者都记录。
#[cfg(target_os = "ios")]
async fn apply_ios_input_policy(
    app: &tauri::AppHandle,
    terminal: bool,
    source: &str,
    subject: &str,
    load_seq: Option<u64>,
    doc_gen: u64,
) {
    use std::sync::atomic::Ordering;
    use tokio::sync::oneshot;
    let Some(window) = app.get_webview_window("main") else {
        ios_scroll_policy_log(app, &format!("{source} subject={subject} terminal={terminal} result=no-main-window"));
        return;
    };
    let (tx, rx) = oneshot::channel::<Result<(bool, bool, &'static str, String, &'static str), String>>();
    let dispatched = window.with_webview(move |wv| {
        let outcome = (|| unsafe {
            use objc2::runtime::AnyObject;
            let stale = match load_seq {
                Some(seq) => {
                    seq != ios_scroll_policy::LOAD_SEQ.load(Ordering::SeqCst)
                        || doc_gen != ios_scroll_policy::DOC_GEN.load(Ordering::SeqCst)
                }
                None => doc_gen != ios_scroll_policy::DOC_GEN.load(Ordering::SeqCst),
            };
            if stale {
                return Err("stale-request".to_string());
            }
            let wk = &*(wv.inner() as *const AnyObject);
            let scroll_view: objc2::rc::Retained<AnyObject> = objc2::msg_send![wk, scrollView];
            // Native entry points restored on every page (codex v3): wry
            // defaults bounces off; keep scroll enabled so UIKit's gesture
            // candidates stay the well-known baseline.
            let _: () = objc2::msg_send![&*scroll_view, setScrollEnabled: true];
            let _: () = objc2::msg_send![&*scroll_view, setBounces: true];
            // Pinch/zoom: the root scrollView's pinch recognizer is the
            // WKWebView page-zoom owner. It is a PUBLIC nullable property —
            // with zooming disallowed it does not exist, so receive
            // Option<Retained> (Retained-from-nil aborts the process from
            // inside tao's extern-C runloop handler; crash 2026-11-12
            // 16:11). `zoomEnabled` itself is UIKit SPI — do not call it;
            // an absent recognizer already means "no zoom gesture".
            // P1 (codex post-A1): root pinch is disabled for EVERY document.
            // The old `!terminal` keyed on the terminal.html entry, but that
            // one document contains the session list, previews and onboarding
            // flows — and a pinch-out there zoomed the whole WebView. Local
            // zoom features (image pinch via files.js, terminal font pinch
            // via gestures_methods.js) never depended on the root recognizer.
            let pinch: Option<objc2::rc::Retained<AnyObject>> =
                objc2::msg_send![&*scroll_view, pinchGestureRecognizer];
            let pinch_state = match &pinch {
                Some(recognizer) => {
                    let _: () = objc2::msg_send![&**recognizer, setEnabled: false];
                    let readback: bool = objc2::msg_send![&**recognizer, isEnabled];
                    if readback { "enabled" } else { "disabled" }
                }
                None => "absent",
            };
            let _: () = objc2::msg_send![&*scroll_view, setBouncesZoom: false];
            // P1b range-lock REMOVED (PinchProof `range` experiment +
            // WKWebViewIOS.mm source): WebKit's _updateScrollViewForTransaction
            // unconditionally rewrites min/max zoom scale from the viewport
            // config on every rendering commit — a one-shot setter cannot
            // hold. The durable fix is the arbitration-layer guard installed
            // at setup (ios_input_policy::install_root_pinch_guard); the
            // zoom readback below stays for forensics.
            let min_zoom: f64 = objc2::msg_send![&*scroll_view, minimumZoomScale];
            let max_zoom: f64 = objc2::msg_send![&*scroll_view, maximumZoomScale];
            let zoom_now: f64 = objc2::msg_send![&*scroll_view, zoomScale];
            let scroll_readback: bool = objc2::msg_send![&*scroll_view, isScrollEnabled];
            let bounces_readback: bool = objc2::msg_send![&*scroll_view, bounces];
            let bounces_zoom_readback: bool = objc2::msg_send![&*scroll_view, bouncesZoom];
            let zoom_state = format!("zoom:{zoom_now:.3}/{min_zoom:.3}-{max_zoom:.3}");
            // Orientation forensics (codex A1, one-way trackpad scroll):
            // WebKit folds an UNKNOWN (sceneless) interface orientation into
            // portrait — record window/scene presence and the scene's
            // interface orientation so the next field dump can tie the
            // wheel-axis anomaly to the actual native state. Read-only.
            let scene_state: String = (|| {
                let window: Option<objc2::rc::Retained<AnyObject>> =
                    objc2::msg_send![wk, window];
                let window = window?;
                let scene: Option<objc2::rc::Retained<AnyObject>> =
                    objc2::msg_send![&*window, windowScene];
                let scene = scene?;
                let orientation: i32 = objc2::msg_send![&*scene, interfaceOrientation];
                Some(format!("scene=ok ifo={orientation}"))
            })()
            .unwrap_or_else(|| "scene=MISSING".to_string());
            Ok((
                scroll_readback,
                bounces_readback,
                pinch_state,
                format!("{scene_state} {zoom_state}"),
                if bounces_zoom_readback { "bz:true" } else { "bz:false" },
            ))
        })();
        let _ = tx.send(outcome);
    });
    let line = match dispatched {
        Err(error) => format!("{source} subject={subject} terminal={terminal} result=dispatch-failed error={error}"),
        Ok(()) => match rx.await {
            Ok(Ok((scroll, bounces, pinch, scene, bz))) => format!(
                "{source} subject={subject} terminal={terminal} result=executed readback=scroll:{scroll},bounces:{bounces},pinch:{pinch},{bz} {scene}"
            ),
            Ok(Err(reason)) => format!("{source} subject={subject} terminal={terminal} result=skipped reason={reason}"),
            Err(_) => format!("{source} subject={subject} terminal={terminal} result=no-completion"),
        },
    };
    ios_scroll_policy_log(app, &line);
}

/// 策略动作日志：append 到 <app-data>/ios-scroll-policy.log（导航级低频，
/// 每次 O(1) 行）。stderr 在 sim/xcodebuild 环境下抓不到，文件是唯一
/// 可靠取证通道（B' 失败原因定位时实测）。
#[cfg(target_os = "ios")]
fn ios_scroll_policy_log(app: &tauri::AppHandle, line: &str) {
    use std::io::Write as _;
    let Ok(dir) = app.path().app_data_dir() else { return };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("ios-scroll-policy.log"))
    else {
        return;
    };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let _ = writeln!(file, "{ts} {line}");
}

/// Return the user to the connection form with the cached omts URL preserved
/// (?edit=1 pre-fills it instead of clearing). Invoked by the omta "modify
/// connection" entry in Settings. Same origin keeps Tauri IPC alive on the
/// onboarding page.
#[tauri::command]
fn omtn_reconfigure(app: tauri::AppHandle, profile_id: Option<String>) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "main window not found".to_string())?;
    connections::close_all_connections();
    let mut target = url::Url::parse(&format!("{}/onboarding.html?edit=1", local_omta_origin()))
        .map_err(|e| e.to_string())?;
    if let Some(id) = profile_id {
        workspace_profiles::require_workspace(&window)?;
        let root = if id.is_empty() { String::new() } else { workspace_profiles::account(&id)?.web_base_url };
        target.query_pairs_mut().append_pair("account", &root);
    }
    window.navigate(target).map_err(|e| e.to_string())
}

/// Open the admin page. On mobile omtn has a single window, so navigate the
/// main webview to the local admin.html loader (same origin keeps the JWT in
/// localStorage — admin.html runs in shell mode). The url arg is accepted for
/// parity with the desktop command but ignored (local admin.html, never
/// remote — issue #84).
#[tauri::command]
fn open_admin_window(app: tauri::AppHandle, _url: String) -> Result<(), String> {
    workspace_profiles::clear_admin_selection();
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "main window not found".to_string())?;
    connections::close_all_connections();
    let target = url::Url::parse(&format!("{}/admin.html", local_omta_origin()))
        .map_err(|e| e.to_string())?;
    window.navigate(target).map_err(|e| e.to_string())
}

fn embedded_omta_entry(entry: &str) -> Result<&'static str, String> {
    match entry {
        "admin.html" => Ok(include_str!("../../../web/static/admin.html")),
        "index.html" => Ok(include_str!("../../../web/static/index.html")),
        "native-confirm.html" => Ok(include_str!("../../../web/static/native-confirm.html")),
        "oauth-callback.html" => Ok(include_str!("../../../web/static/oauth-callback.html")),
        "onboarding.html" => Ok(include_str!("../../../web/static/onboarding.html")),
        "terminal.html" => Ok(include_str!("../../../web/static/terminal.html")),
        "trusted-devices.html" => Ok(include_str!("../../../web/static/trusted-devices.html")),
        _ => Err(format!("omta entry is not allowed: {entry}")),
    }
}

/// The serve-ledger reporter key for the mobile shell: omtn-android/omtn-ios
/// have exactly ONE WebView (the `main` window — confirm dialogs are native
/// views, not WebViews), so a fixed shell-side key identifies the WebView a
/// page was served to. Desktop instead uses the per-window tauri label. In
/// both cases the identity is shell-owned, never sent by the page: the health
/// gate only trusts the loader's own bookkeeping.
const MOBILE_OMTA_WEBVIEW_REPORTER: &str = "main";

#[cfg(any(target_os = "android", target_os = "ios"))]
static PROFILE_DRAFT: std::sync::Mutex<Option<(String, String, Option<String>)>> = std::sync::Mutex::new(None);

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn oauth_login_profile(
    page: &url::Url,
    draft: Option<&(String, String, Option<String>)>,
) -> Result<Option<(String, String)>, &'static str> {
    if page.as_str().split(['?', '#']).next() != Some(&format!("{}/terminal.html", local_omta_origin())) {
        return Err("open the local sign-in page first");
    }
    let Some((_, id)) = page.query_pairs().find(|(key, _)| key == "profileDraft") else {
        return Ok(None);
    };
    draft.filter(|d| d.0 == id)
        .map(|d| Some((d.0.clone(), d.1.clone())))
        .ok_or("profile sign-in expired")
}

fn profile_login_url(app: &tauri::AppHandle) -> Option<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    { let _ = app; None }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let url = app.get_webview_window("main")?.url().ok()?;
        oauth_login_profile(&url, PROFILE_DRAFT.lock().unwrap().as_ref())
            .ok().flatten().map(|(_, server)| server)
    }
}

#[tauri::command]
async fn omta_load_entry(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
    app: tauri::AppHandle,
    entry: String,
) -> Result<String, String> {
    if entry == "terminal.html" {
        omtn_remote_debug::page_replaced(MOBILE_OMTA_WEBVIEW_REPORTER);
        workspace_profiles::clear_admin_selection();
    }
    let fallback = embedded_omta_entry(&entry)?;
    let profile_login_url = profile_login_url(&app);
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let runtime = runtime.inner().clone();
    // Stamp the load at receive time (BEFORE the read task runs): only the
    // WebView's latest load may publish its evidence, so a slow blocking-pool
    // read that finishes after a newer load began cannot overwrite that newer
    // load's record (codex round-4). Stamping here — not inside the task —
    // keeps the stamp order equal to the invoke arrival order (= document
    // order) even when the blocking pool is saturated.
    let load = runtime.begin_omta_load(MOBILE_OMTA_WEBVIEW_REPORTER);
    // 根滚动策略的内容层请求凭证（codex r2）：请求序号使更早的读取在
    // 完成后不再覆盖新页面的策略；文档代次绑定「发起请求的文档」——
    // 读取期间主文档被重新提交（真导航）则本请求过期。两者都在主线程
    // 执行 setter 时复检（apply_ios_scroll_policy 闭包内）。
    #[cfg(target_os = "ios")]
    let (load_seq, doc_gen, entry_for_policy) = {
        use std::sync::atomic::Ordering;
        (
            ios_scroll_policy::LOAD_SEQ.fetch_add(1, Ordering::SeqCst) + 1,
            ios_scroll_policy::DOC_GEN.load(Ordering::SeqCst),
            entry.clone(),
        )
    };
    let html = tokio::task::spawn_blocking(move || {
        tracing::debug!(entry, "omtn: omta_load_entry requested");
        // Capture the window BEFORE the read: a page read out of an older
        // window is that window's evidence, never a newer activation's (a hot
        // swap can open a window while this load is in flight).
        let generation = runtime.current_generation_unlocked();
        let (source, html) = match omtn_shell::read_active_entry(&app_data_dir, &entry) {
            Ok(Some(html)) if entry == "terminal.html"
                && (!omtn_shell::declares_omta_capability(&html, "workspace-first-v1")
                    || !omtn_shell::declares_omta_capability(&html, "remote-debug-direct-v1")) =>
            {
                (omtn_shell::ServedEntrySource::BundledFallback, fallback.to_string())
            }
            Ok(Some(html))
                if matches!(entry.as_str(), "onboarding.html" | "terminal.html")
                    && !omtn_shell::declares_omta_capability(&html, "direct-profile-v1")
                    && local_devices::load().is_ok_and(|devices| !devices.is_empty()) =>
            {
                (omtn_shell::ServedEntrySource::BundledFallback, fallback.to_string())
            }
            Ok(Some(html)) => {
                tracing::debug!(
                    entry,
                    bytes = html.len(),
                    "omtn: omta_load_entry served from active"
                );
                (omtn_shell::ServedEntrySource::Active, html)
            }
            Ok(None) => {
                tracing::debug!(entry, "omtn: omta_load_entry served from bundled fallback");
                (
                    omtn_shell::ServedEntrySource::BundledFallback,
                    fallback.to_string(),
                )
            }
            Err(error) => {
                tracing::warn!(
                    entry,
                    error,
                    "active omta rejected; using embedded fallback"
                );
                (
                    omtn_shell::ServedEntrySource::BundledFallback,
                    fallback.to_string(),
                )
            }
        };
        // gitea#19 follow-up (page-level binding, codex round-3 review; same
        // as the desktop omta_load_entry): the health check may only be
        // committed by the WebView the page was served to, so the source this
        // ONE read produced is recorded against the generation captured
        // before it AND the single mobile WebView key.
        runtime.record_served_entry(
            load,
            generation,
            MOBILE_OMTA_WEBVIEW_REPORTER,
            &entry,
            source,
        );
        // gitea#19 evidence hook: the AVD incident could not be attributed to
        // a serve path after the fact. Record which page actually went out
        // and whether its build stamp disagrees with the updater's live
        // version — the two candidate mechanisms (the OTA page never loaded,
        // or an activated bundle still carrying a stale stamp) leave
        // different traces here.
        omtn_shell::audit_served_entry(&entry, source.as_str(), &html, &app_data_dir);
        // Issue #2: narrow the served page's CSP connect-src to the
        // configured API root so an in-page XSS cannot exfiltrate over
        // fetch/XHR/WS to arbitrary origins. onboarding.html is exempt —
        // its job is to probe the server the user is ABOUT to configure.
        // See omtn_shell::pin_entry_csp_connect_src for semantics and
        // fail-open behavior.
        let html = if omtn_shell::entry_needs_csp_pin(&entry) {
            omtn_shell::pin_entry_csp_connect_src(
                &html,
                profile_login_url.or_else(stored_api_base_url_for_csp_pin).as_deref(),
            )
        } else {
            html
        };
        Ok(html)
    })
    .await
    .map_err(|error| error.to_string())?;
    // 输入策略内容层（最终权威，codex v3）：loader 拿到本次返回的 html
    // 后以 document.write 注入，entry 与实际主文档内容同步——在返回前
    // 应用 pinch 策略，并记录供出内容的长度与 SHA-256 前 8 位（真机
    // 「新壳加载旧页面」的交付取证：版本号相同也无法冒充不同内容）。
    #[cfg(target_os = "ios")]
    if let Ok(served) = html.as_ref() {
        let terminal = ios_scroll_policy::is_terminal_entry(&entry_for_policy);
        let bytes = served.len();
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(served.as_bytes());
        let digest = hasher.finalize();
        let sha8: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
        ios_scroll_policy_log(&app, &format!("serve subject={entry_for_policy} bytes={bytes} sha8={sha8}"));
        apply_ios_input_policy(
            &app,
            terminal,
            "entry",
            &entry_for_policy,
            Some(load_seq),
            doc_gen,
        )
        .await;
    }
    html
}

/// Issue #2: the configured API root for CSP `connect-src` pinning. Mobile:
/// the encrypted-storage `web_base_url` key, current-first — the same
/// selection rule `resolve_saved_web_base_url` applies (it does not fall
/// back to the legacy key when the current key holds a value, so neither do
/// we; legacy-only states fail open to the status-quo policy until
/// onboarding migrates them). Non-mobile builds of this crate (tests,
/// desktop development) have no stored config: pin nothing.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn stored_api_base_url_for_csp_pin() -> Option<String> {
    crate::storage::get_secret(WEB_BASE_URL_KEY)
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn stored_api_base_url_for_csp_pin() -> Option<String> {
    None
}

/// issue #16 W5-05: origins the page may have a release catalog fetched
/// from natively — see `installer::assert_page_catalog_url` (omtn-desktop
/// has the twin). The official channels plus the source the user CONFIRMED
/// natively on mobile: the saved omta manifest (the omtn catalog is
/// store-managed here, so there is no saved one). The server root is
/// deliberately not a source (codex round 3): its first value is saved
/// without a confirmation, so the page alone decides it.
#[cfg(all(target_os = "android", feature = "apk-installer"))]
pub(crate) fn trusted_release_origins() -> Vec<String> {
    let mut saved: Vec<String> = Vec::new();
    if let Ok(config) = read_stored_omta_update_config() {
        saved.extend(config.manifest_url);
    }
    crate::installer::trusted_release_origins_from(saved)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn read_stored_omta_update_config_raw() -> Result<omtn_shell::OmtaUpdateConfig, String> {
    let Some(bytes) =
        crate::storage::get_secret(OMTA_UPDATE_CONFIG_KEY).map_err(|error| error.to_string())?
    else {
        return Ok(Default::default());
    };
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid stored omta config: {error}"))
}

/// Zero-config default channel: the official GitHub release channel
/// (gitea#14, matching omtn-desktop), verified against the build's embedded
/// release key via validate_update_config's builtin-pin fallback. Mirrors
/// omtn-desktop's read_omta_update_config_from_value. An explicitly stored
/// URL always wins — a self-hosted or mirrored channel (the old
/// `<server>/dist/omta-update.json` shape, or a gitea release-host channel)
/// is just an explicit URL pointing at its manifest, so no dedicated config
/// shape is needed.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn read_stored_omta_update_config() -> Result<omtn_shell::OmtaUpdateConfig, String> {
    read_stored_omta_update_config_from(read_stored_omta_update_config_raw()?)
}

/// Host-testable too: the explicit-vs-default selection is pure (no storage
/// access), so `cargo test -p omtn-android` pins the production logic instead
/// of a parallel test-only copy. The storage read stays android/ios-only.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn read_stored_omta_update_config_from(
    mut stored: omtn_shell::OmtaUpdateConfig,
) -> Result<omtn_shell::OmtaUpdateConfig, String> {
    stored.manifest_url = Some(effective_manifest_url(stored.manifest_url.as_deref()));
    Ok(stored)
}

/// Shared submit handling for `omta_update_set_config`, mirroring
/// omtn-desktop's normalize_submitted_manifest_url + validated_effective_
/// submission pair: echoing the default URL normalizes to "follow", and the
/// gate view carries the EFFECTIVE channel (empty submit → default URL) for
/// comparison and display, while `submitted` keeps the raw shape for
/// persistence. Pure (validate + the URL helpers) so host tests exercise the
/// production submit path directly.
#[cfg(any(target_os = "android", target_os = "ios", test))]
struct SubmittedChannel {
    submitted: omtn_shell::OmtaUpdateConfig,
    gate_view: omtn_shell::OmtaUpdateConfigView,
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn prepare_submitted_channel(
    mut submitted: omtn_shell::OmtaUpdateConfig,
    stored_raw: &omtn_shell::OmtaUpdateConfig,
    previous_pin: Option<&str>,
) -> Result<SubmittedChannel, String> {
    let explicit = stored_raw
        .manifest_url
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    if !explicit
        && submitted.manifest_url.as_deref().map(str::trim) == Some(DEFAULT_OMTA_MANIFEST_URL)
    {
        // The echoed default must not be persisted as an explicit override.
        submitted.manifest_url = None;
    }
    let mut gate = submitted.clone();
    // A blank URL is "follow", not a literal empty-string URL (validate
    // would trim it to None afterwards anyway) — project it FIRST or a
    // blank submit would gate as "URL → none" while actually following.
    if gate
        .manifest_url
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        gate.manifest_url = None;
    }
    if gate.manifest_url.is_none() {
        gate.manifest_url = Some(effective_manifest_url(None));
    }
    let gate_view =
        omtn_shell::validate_update_config(gate, previous_pin, BUILTIN_OMTA_PUBKEY_B64)?;
    Ok(SubmittedChannel {
        submitted,
        gate_view,
    })
}

/// The effective update config: the stored (user-gated) view with the
/// builtin release pubkey filled in when nothing is stored yet — the same
/// view `omta_update_get_config` presents. The APK-installer's signature
/// pin goes through this so a fresh install verifies against the embedded
/// release key instead of failing with "no release pubkey pin configured".
/// (android+ios gate per the mobile contract; iOS has no installer module,
/// so the function simply has no caller there.)
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn effective_omta_update_config() -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    let stored = read_stored_omta_update_config_raw()?;
    let explicit = stored
        .manifest_url
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    let mut view = omtn_shell::validate_update_config(
        read_stored_omta_update_config_from(stored)?,
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    view.manifest_url_derived = !explicit;
    Ok(view)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn write_stored_omta_update_config(
    config: &omtn_shell::OmtaUpdateConfigView,
) -> Result<(), String> {
    let stored = omtn_shell::OmtaUpdateConfig {
        update_enabled: config.update_enabled,
        manifest_url: config.manifest_url.clone(),
        allow_http: config.allow_http,
        pinned_pubkey_b64: config.pinned_pubkey_b64.clone(),
    };
    let bytes = serde_json::to_vec(&stored).map_err(|error| error.to_string())?;
    crate::storage::set_secret(OMTA_UPDATE_CONFIG_KEY, &bytes).map_err(|error| error.to_string())
}

/// Serializes every update-channel write so the gate decision is made
/// against the same stored state the write lands on — the probe-then-apply
/// gap in `omta_update_set_config` let a racing command silently roll back a
/// channel change the user had just confirmed through the dialog (#189 N2
/// review). Guard only ever held across synchronous storage I/O, never
/// across an await.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn omta_config_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---- omtn self-update check policy (gitea#27) -------------------------------
//
// Mobile is store-managed: these commands only store/read the startup-check
// flag (store builds default ON — the check is notify-only and the store
// owns updates). There is deliberately NO omtn_update_check_now here; omta
// renders the store note instead of a "check now" button and its startup
// policy tolerates the missing command (caught rejection).

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn omtn_update_check_settings() -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(|| {
        let raw = crate::storage::get_secret(OMTN_STARTUP_CHECK_KEY)
            .map_err(|error| error.to_string())?;
        Ok(serde_json::json!({
            "enabled": crate::shell_config::omtn_startup_check_from_stored(raw.as_deref()),
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn omtn_update_check_set(enabled: bool) -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(move || {
        crate::storage::set_secret(
            OMTN_STARTUP_CHECK_KEY,
            if enabled { b"1" as &[u8] } else { b"0" },
        )
        .map_err(|error| error.to_string())?;
        Ok(serde_json::json!({ "enabled": enabled }))
    })
    .await
    .map_err(|error| error.to_string())?
}

fn mobile_store_kind() -> Option<omtn_store_update::StoreKind> {
    #[cfg(target_os = "ios")]
    {
        return Some(omtn_store_update::StoreKind::AppleAppStore);
    }
    #[cfg(all(target_os = "android", not(feature = "apk-installer")))]
    {
        return Some(omtn_store_update::StoreKind::GooglePlay);
    }
    #[cfg(not(any(
        target_os = "ios",
        all(target_os = "android", not(feature = "apk-installer"))
    )))]
    {
        None
    }
}

#[tauri::command]
async fn omtn_store_update_check(
    app: tauri::AppHandle,
) -> Result<omtn_store_update::StoreUpdateCheckStatus, String> {
    let store = mobile_store_kind().ok_or_else(|| "not a store-managed build".to_string())?;
    let current_version = app.package_info().version.to_string();
    let client = omtn_store_update::build_default_client()?;
    omtn_store_update::check_store_update(store, &current_version, &client).await
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn omta_update_get_config() -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    tokio::task::spawn_blocking(|| {
        // Single storage read: the raw stored config answers both the
        // provenance flag and (via the fallback) the effective channel, so
        // the view can never pair one snapshot's URL with another's flag.
        let stored = read_stored_omta_update_config_raw()?;
        let explicit = stored
            .manifest_url
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let mut view = omtn_shell::validate_update_config(
            read_stored_omta_update_config_from(stored)?,
            None,
            BUILTIN_OMTA_PUBKEY_B64,
        )?;
        view.manifest_url_derived = !explicit;
        Ok(view)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn omta_update_get_config() -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    omtn_shell::validate_update_config(Default::default(), None, BUILTIN_OMTA_PUBKEY_B64)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn omta_update_set_config(
    app: tauri::AppHandle,
    config: omtn_shell::OmtaUpdateConfig,
) -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    // Issue #128: rotating an already-pinned OTA pubkey re-roots the update
    // channel — require native confirmation before it takes effect.
    // Issue #189 (N2): the gate covers the whole channel, not just the pin —
    // a changed manifest_url re-roots the update source and enabling
    // allow_http downgrades to plaintext; both were silently reachable from
    // renderer JS while the pin stayed put. Disabling allow_http strictens
    // and applies directly. (NOTE: this fn is android-cfg and never compiled
    // by host gates — keep it simple; clone into the closure instead of
    // moving `config`, which is still needed below.)
    let probe_config = config.clone();
    let (gate, pin_rotation, current, validated_probe, normalized_config) =
        tokio::task::spawn_blocking(move || {
            // Single storage read: the raw shape answers explicit-vs-default
            // AND (via the fallback) the effective channel.
            let stored_raw = read_stored_omta_update_config_raw()?;
            let current = omtn_shell::validate_update_config(
                read_stored_omta_update_config_from(stored_raw.clone())?,
                None,
                BUILTIN_OMTA_PUBKEY_B64,
            )?;
            let prepared = prepare_submitted_channel(
                probe_config,
                &stored_raw,
                current.pinned_pubkey_b64.as_deref(),
            )?;
            let validated = prepared.gate_view;
            // Issue #182: a first-time pin (None -> Some) re-roots the update
            // channel exactly like a rotation — the shared helper gates it too.
            Ok::<_, String>((
                omtn_shell::update_channel_confirm_required(&current, &validated),
                validated.pinned_pubkey_b64 != current.pinned_pubkey_b64,
                current,
                validated,
                prepared.submitted,
            ))
        })
        .await
        .map_err(|error| error.to_string())??;
    if gate {
        // The gate covers a channel re-root (new manifest URL and/or pin
        // rotation and/or allow_http downgrade). Ask over the system dialog
        // (confirm_dialog), showing exactly what changes, then apply the
        // FROZEN normalized submission inline — the old navigate-to-page
        // shape reloaded omta and needed a separate resolver to persist the
        // frozen config.
        let mut lines = Vec::new();
        let zh = confirm_dialog::system_prefers_chinese();
        if zh {
            lines.push(format!(
                "当前源：{}",
                current
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "（自动跟随）".to_string())
            ));
            lines.push(format!(
                "新源：{}",
                validated_probe
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "（自动跟随）".to_string())
            ));
            if pin_rotation {
                lines.push("更新通道公钥将被更换：".to_string());
                lines.push(format!(
                    "旧：{}",
                    current.pinned_pubkey_b64.clone().unwrap_or_default()
                ));
                lines.push(format!(
                    "新：{}",
                    validated_probe
                        .pinned_pubkey_b64
                        .clone()
                        .unwrap_or_default()
                ));
            }
            if validated_probe.allow_http && !current.allow_http {
                lines.push("将允许 HTTP 明文更新源。".to_string());
            }
        } else {
            lines.push(format!(
                "Current source: {}",
                current
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "(auto)".to_string())
            ));
            lines.push(format!(
                "New source: {}",
                validated_probe
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "(auto)".to_string())
            ));
            if pin_rotation {
                lines.push("The update channel pubkey will be replaced:".to_string());
                lines.push(format!(
                    "Old: {}",
                    current.pinned_pubkey_b64.clone().unwrap_or_default()
                ));
                lines.push(format!(
                    "New: {}",
                    validated_probe
                        .pinned_pubkey_b64
                        .clone()
                        .unwrap_or_default()
                ));
            }
            if validated_probe.allow_http && !current.allow_http {
                lines.push("Plain-HTTP (allow_http) update sources will be permitted.".to_string());
            }
        }
        let cfg = if zh {
            confirm_dialog::DialogConfirm::zh("更改更新通道", lines.join("\n"))
        } else {
            confirm_dialog::DialogConfirm::en("Change update channel", lines.join("\n"))
        };
        if !confirm_dialog::confirm(&app, cfg).await? {
            return Err("update channel change was declined".to_string());
        }
        // Apply the frozen normalized submission under the write lock with
        // the same re-validation the resolver used — never through the
        // gated tail below (it would re-ask for what was just approved).
        let frozen = normalized_config;
        return tokio::task::spawn_blocking(move || {
            let _guard = omta_config_write_lock();
            let stored_raw = read_stored_omta_update_config_raw()?;
            let current = omtn_shell::validate_update_config(
                read_stored_omta_update_config_from(stored_raw.clone())?,
                None,
                BUILTIN_OMTA_PUBKEY_B64,
            )?;
            let stored_view = omtn_shell::validate_update_config(
                frozen,
                current.pinned_pubkey_b64.as_deref(),
                BUILTIN_OMTA_PUBKEY_B64,
            )?;
            write_stored_omta_update_config(&stored_view)?;
            let stored_after = read_stored_omta_update_config_raw()?;
            let explicit_after = stored_after
                .manifest_url
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty());
            let mut view = omtn_shell::validate_update_config(
                read_stored_omta_update_config_from(stored_after)?,
                None,
                BUILTIN_OMTA_PUBKEY_B64,
            )?;
            view.manifest_url_derived = !explicit_after;
            Ok(view)
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    tokio::task::spawn_blocking(move || {
        // Direct apply — under the write lock, re-gate against the state that
        // is stored NOW: the snapshot from the probe above may be stale (e.g.
        // a confirmation just landed). Writing a config that now constitutes
        // a channel change would silently re-route what the user just
        // confirmed — refuse and make the caller retry.
        let _guard = omta_config_write_lock();
        let stored_raw = read_stored_omta_update_config_raw()?;
        let current = omtn_shell::validate_update_config(
            read_stored_omta_update_config_from(stored_raw.clone())?,
            None,
            BUILTIN_OMTA_PUBKEY_B64,
        )?;
        let prepared =
            prepare_submitted_channel(config, &stored_raw, current.pinned_pubkey_b64.as_deref())?;
        if omtn_shell::update_channel_confirm_required(&current, &prepared.gate_view) {
            return Err(
                "update channel changed since the gate check — save declined, retry".to_string(),
            );
        }
        // Persist the RAW submission shape (empty URL stays "follow"),
        // re-validated; the returned view reports the freshly persisted,
        // effective channel.
        let stored_view = omtn_shell::validate_update_config(
            prepared.submitted,
            current.pinned_pubkey_b64.as_deref(),
            BUILTIN_OMTA_PUBKEY_B64,
        )?;
        write_stored_omta_update_config(&stored_view)?;
        let stored_after = read_stored_omta_update_config_raw()?;
        let explicit_after = stored_after
            .manifest_url
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let mut view = omtn_shell::validate_update_config(
            read_stored_omta_update_config_from(stored_after)?,
            None,
            BUILTIN_OMTA_PUBKEY_B64,
        )?;
        view.manifest_url_derived = !explicit_after;
        Ok(view)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn omta_update_set_config(
    _config: omtn_shell::OmtaUpdateConfig,
) -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    Err("omta update configuration is only available on Android".to_string())
}

#[tauri::command]
async fn omta_update_get_status(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
) -> Result<OmtaUpdateStatus, String> {
    let runtime = runtime.inner().clone();
    let state = tokio::task::spawn_blocking(move || runtime.snapshot())
        .await
        .map_err(|error| error.to_string())??;
    Ok(omtn_shell::omta_update_status_from_state(&state))
}

// Play builds require HTTPS for update manifests, bundles, and redirects,
// including when older persisted settings opted in to HTTP.
fn update_allow_http(requested: bool, play_build: bool) -> bool {
    requested && !play_build
}

#[tauri::command]
async fn omta_update_check(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
) -> Result<OmtaUpdateStatus, String> {
    omta_check_target(runtime, None).await
}

#[tauri::command]
async fn omta_update_version(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
    version: String,
) -> Result<OmtaUpdateStatus, String> {
    omta_check_target(runtime, Some(version)).await
}

async fn omta_check_target(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
    target: Option<String>,
) -> Result<OmtaUpdateStatus, String> {
    let mut config = omta_update_get_config().await?;
    config.allow_http = update_allow_http(
        config.allow_http,
        cfg!(all(target_os = "android", feature = "billing")),
    );
    let runtime = runtime.inner().clone();
    let check_runtime = runtime.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        match target {
            Some(version) => check_runtime.check_for_version(
                &config, crate::proxy_config::egress_for_updater(), Some(&version),
            ),
            None => check_runtime.check_for_update(&config, crate::proxy_config::egress_for_updater()),
        }
    })
    .await
    .map_err(|error| error.to_string())??;
    let state = runtime.snapshot()?;
    Ok(match outcome {
        omta_updater::InstallOutcome::UpToDate => OmtaUpdateStatus {
            state: "up_to_date".to_string(),
            current_version: state.current_version,
            latest_version: None,
            built_at: None,
            message: "omta is up to date".to_string(),
            source: None,
            changelog: None,
        },
        omta_updater::InstallOutcome::Quarantined { version } => OmtaUpdateStatus {
            state: "quarantined".to_string(),
            current_version: state.current_version,
            latest_version: Some(version.clone()),
            built_at: None,
            message: format!("omta {version} is quarantined after a failed health check"),
            source: None,
            changelog: None,
        },
        omta_updater::InstallOutcome::UpdateReady {
            new_version,
            built_at,
            ..
        } => OmtaUpdateStatus {
            state: "update_ready".to_string(),
            current_version: state.current_version,
            latest_version: Some(new_version.clone()),
            built_at: Some(built_at),
            message: format!("omta {new_version} will activate after restart"),
            source: None,
            changelog: None,
        },
    })
}

/// The effective activation pin RIGHT NOW: the stored config's explicit
/// pin with the same builtin fallback every validate path applies. Used by
/// BOTH activation paths — `OmtaRuntime::initialize` (boot-time pending
/// reactivation) and `omta_update_activate_now` (hot swap) — so neither
/// ever runs on a stale snapshot of the config (see the command for the
/// field report; codex round-3 P1-1).
#[cfg(any(target_os = "android", target_os = "ios"))]
fn read_effective_activation_pin() -> Option<String> {
    let config = read_stored_omta_update_config().ok()?;
    omtn_shell::validate_update_config(config, None, BUILTIN_OMTA_PUBKEY_B64)
        .ok()?
        .pinned_pubkey_b64
}

/// Host build stub: the command itself compiles on host (it is registered
/// unconditionally), but there is no mobile config storage to read.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn read_effective_activation_pin() -> Option<String> {
    None
}

/// Hot-swap a downloaded (pending) omta at runtime — the android twin of the
/// desktop command; see that one for the full rationale. Android is
/// single-window, so the rollback watchdog reloads "main".
#[tauri::command]
async fn omta_update_activate_now(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
    window: tauri::WebviewWindow,
) -> Result<bool, String> {
    // Activation must re-verify against the CURRENT stored config, not the
    // boot-time snapshot: a user who saves their channel pin after launch
    // would otherwise activate with no pin at all and quarantine the bundle
    // they just downloaded (2026-11-09 field report). The builtin fallback
    // matches every other effective-pin consumer.
    let pin_b64 = tokio::task::spawn_blocking(read_effective_activation_pin)
        .await
        .map_err(|error| error.to_string())?;
    let activate_runtime = runtime.inner().clone();
    let activated =
        tokio::task::spawn_blocking(move || activate_runtime.activate_now(pin_b64.as_deref()))
            .await
            .map_err(|error| error.to_string())?
            .inspect_err(|error| {
                // F6: a failed swap strands the state in Swapping until
                // restart — the reason must be findable in logs.
                tracing::error!("omta hot-swap activation failed: {error}");
            })?;
    if let Some(window_generation) = activated {
        let watchdog_runtime = runtime.inner().clone();
        let app_handle = window.app_handle().clone();
        omtn_shell::spawn_omta_health_watchdog(
            &watchdog_runtime,
            crate::shell_config::bundled_omta_version(),
            window_generation,
            OMTA_HEALTH_CHECK_DEADLINE_SECS,
            true,
            move || {
                if let Some(window) = app_handle.get_webview_window("main") {
                    if let Ok(url) = window.url() {
                        let _ = window.navigate(url);
                    }
                }
            },
        );
    }
    Ok(activated.is_some())
}

/// Side-effect-free probe: fetch and verify the signed manifest, compare
/// versions, and report availability without downloading or staging. omta uses
/// this to show a new version and ask for confirmation before applying it.
#[tauri::command]
async fn omta_update_probe(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
) -> Result<OmtaUpdateStatus, String> {
    let mut config = omta_update_get_config().await?;
    config.allow_http = update_allow_http(
        config.allow_http,
        cfg!(all(target_os = "android", feature = "billing")),
    );
    let runtime = runtime.inner().clone();
    let probe_runtime = runtime.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        probe_runtime.probe_for_update(&config, crate::proxy_config::egress_for_updater())
    })
    .await
    .map_err(|error| error.to_string())??;
    let state = runtime.snapshot()?;
    Ok(match outcome {
        omta_updater::ProbeOutcome::UpToDate => OmtaUpdateStatus {
            state: "up_to_date".to_string(),
            current_version: state.current_version,
            latest_version: None,
            built_at: None,
            message: "omta is up to date".to_string(),
            source: None,
            changelog: None,
        },
        omta_updater::ProbeOutcome::UpdateReady {
            new_version,
            built_at,
            changelog,
        } => OmtaUpdateStatus {
            state: "update_ready".to_string(),
            current_version: state.current_version,
            latest_version: Some(new_version.clone()),
            built_at: Some(built_at),
            message: format!("omta {new_version} is staged and awaiting activation"),
            source: None,
            changelog,
        },
        omta_updater::ProbeOutcome::Quarantined { version } => OmtaUpdateStatus {
            state: "quarantined".to_string(),
            current_version: state.current_version,
            latest_version: Some(version.clone()),
            built_at: None,
            message: format!("omta {version} is quarantined after a failed health check"),
            source: None,
            changelog: None,
        },
        omta_updater::ProbeOutcome::Available {
            new_version,
            built_at,
            changelog,
        } => OmtaUpdateStatus {
            state: "available".to_string(),
            current_version: state.current_version,
            latest_version: Some(new_version.clone()),
            built_at: Some(built_at),
            message: format!("omta {new_version} is available"),
            source: None,
            changelog,
        },
    })
}

/// What the side-effect-free omta channel validate reports back to the
/// settings UI — the same shape omtn-desktop's OmtaChannelProbe returns.
#[derive(Clone, serde::Serialize)]
struct OmtaChannelProbe {
    manifest_url: String,
    latest_version: String,
    pubkey_fingerprint: String,
}

/// Candidate resolution for omta_update_channel_validate — pure (no
/// storage, no network) so `cargo test -p omtn-android` pins the production
/// semantics on host, mirroring the read_stored_omta_update_config_from
/// split. Semantics match omtn-desktop's command: an absent/blank pin keeps
/// the CURRENT pin (the omta channel has no "reset to builtin" gesture, so
/// blank must not verify against a different key than a save would keep);
/// an absent/blank URL falls back to the default channel.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn omta_validate_candidate(
    manifest_url: Option<&str>,
    pubkey_b64: Option<&str>,
    allow_http: Option<bool>,
    current: &omtn_shell::OmtaUpdateConfig,
) -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    let pin_b64 = match pubkey_b64 {
        Some(raw) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        _ => current.pinned_pubkey_b64.clone(),
    };
    let manifest_url = match manifest_url {
        Some(raw) if !raw.trim().is_empty() => raw.trim().to_string(),
        _ => DEFAULT_OMTA_MANIFEST_URL.to_string(),
    };
    omtn_shell::validate_update_config(
        omtn_shell::OmtaUpdateConfig {
            update_enabled: true,
            manifest_url: Some(manifest_url),
            allow_http: allow_http.unwrap_or(current.allow_http),
            pinned_pubkey_b64: pin_b64,
        },
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    )
}

/// Decode a validated canonical pin into the raw 32 bytes
/// verify_signed_manifest wants. Mirrors omtn-desktop's decode_pin_b64.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn decode_pin_b64(encoded: &str) -> Result<[u8; 32], String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| "pinned public key is not valid base64".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "pinned public key must be 32 bytes".to_string())
}

/// Side-effect-free candidate validation for the omta channel's custom
/// mirror "verify" — the mobile counterpart of omtn-desktop's
/// omta_update_channel_validate. Mobile shells previously shipped no
/// validate command, so the web UI gated the custom-mirror add on desktop
/// only (OMTN_CONTRACT's own comment says android keeps the direct save);
/// OMTN_CONTRACT 8 opens it here. Fetch + verify the WOULD-BE channel's
/// manifest and report what it carries — manifest only, no bundle download,
/// no staging, nothing persisted. Deliberately NOT
/// OmtaRuntime::probe_for_update: the updater short-circuits to a pending
/// bundle without fetching a new candidate, which would report the pending
/// version as if the candidate carried it (desktop codex review Q7 — the
/// same trap here).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn omta_update_channel_validate(
    _app: tauri::AppHandle,
    manifest_url: Option<String>,
    pubkey_b64: Option<String>,
    allow_http: Option<bool>,
) -> Result<OmtaChannelProbe, String> {
    let current = read_stored_omta_update_config()?;
    let validated = omta_validate_candidate(
        manifest_url.as_deref(),
        pubkey_b64.as_deref(),
        allow_http,
        &current,
    )?;
    let fingerprint = validated
        .pubkey_fingerprint
        .clone()
        .ok_or("no pin key resolved — enter a pin key")?;
    let url = validated.manifest_url.clone().unwrap_or_default();
    let allow_http = update_allow_http(
        validated.allow_http,
        cfg!(all(target_os = "android", feature = "billing")),
    );
    let pin = decode_pin_b64(
        validated
            .pinned_pubkey_b64
            .as_deref()
            .ok_or("no pin key resolved — enter a pin key")?,
    )?;
    tokio::task::spawn_blocking(move || {
        omta_updater::http::assert_url_allowed(&url, omta_updater::http::UrlPolicy { allow_http })
            .map_err(|e| e.to_string())?;
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(30))
            // HTTPS-only redirects with a hop cap — the updater's transport
            // rejects an https→http downgrade, so the probe must too, else
            // it would pass candidates the real update path refuses (and
            // leak a plaintext request on the way; desktop round-2 #05).
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("too many redirects");
                }
                if attempt.url().scheme() == "https" {
                    attempt.follow()
                } else {
                    attempt.error("redirect to a non-https URL")
                }
            }));
        // The probe must see the channel the same way the update path does —
        // the same egress decision, or the probe could pass a candidate the
        // proxied update fetch then cannot reach.
        let client =
            omta_updater::http::apply_egress(client, &crate::proxy_config::egress_for_updater())
                .map_err(|e| e.to_string())?
                .build()
                .map_err(|e| e.to_string())?;
        let response = client
            .get(&url)
            .send()
            .map_err(|e| format!("manifest download failed: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("manifest HTTP {}", response.status()));
        }
        // Same cap class the updater applies to metadata documents.
        let bytes = {
            use std::io::Read as _;
            let mut buf = Vec::new();
            response
                .take(1024 * 1024 + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("manifest download failed: {e}"))?;
            if buf.len() > 1024 * 1024 {
                return Err("manifest document is unexpectedly large".to_string());
            }
            buf
        };
        let manifest = omta_updater::manifest::verify_signed_manifest(&bytes, &pin)
            .map_err(|e| e.to_string())?;
        Ok(OmtaChannelProbe {
            manifest_url: url,
            latest_version: manifest.version,
            pubkey_fingerprint: fingerprint,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Host-build stub (the get_config precedent): host runs of this crate's
/// main.rs are development-only and have no stored omta config to verify a
/// candidate against.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn omta_update_channel_validate(
    _manifest_url: Option<String>,
    _pubkey_b64: Option<String>,
    _allow_http: Option<bool>,
) -> Result<OmtaChannelProbe, String> {
    Err("omta_update_channel_validate is mobile-only".to_string())
}

fn valid_omta_version(version: &str) -> bool {
    omtn_shell::valid_omta_version(version)
}

// Async + spawn_blocking: a sync command runs on the MAIN thread, and the
// retry loop below sleeps while the state lock is held elsewhere (a download
// holds it across the whole network fetch). See the desktop omta_ready.
/// gitea #10 forensics: let the page's remote-debug `dumpReloadDiag` merge
/// the shell-side timeline (watchdog lifecycle + navigation intents + the
/// terminate witness) with the localStorage ring. Read-only, fixed file —
/// the app-data reload-diag.log only; no path input from the renderer.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
fn reload_diag_read(limit: Option<usize>) -> Vec<String> {
    let limit = limit.unwrap_or(120).clamp(1, 400);
    let path = omtn_shell::diag_log_path().join("reload-diag.log");
    match std::fs::read_to_string(&path) {
        Ok(content) => content
            .lines()
            .rev()
            .take(limit)
            .map(str::to_string)
            .collect(),
        Err(_) => Vec::new(),
    }
}

// Host builds have no installed mobile diagnostics sink.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
fn reload_diag_read(limit: Option<usize>) -> Vec<String> {
    let _ = limit;
    Vec::new()
}


#[tauri::command]
async fn omta_ready(
    // Leading underscore: only the iOS build consumes the handle (P1b zoom
    // re-apply); other targets would trip unused_variables.
    _app: tauri::AppHandle,
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
    version: String,
) -> Result<bool, String> {
    if !valid_omta_version(&version) {
        return Err("invalid omta version".to_string());
    }
    // P1b: the page just reported ready — the ONE deterministic moment the
    // final content is live. Re-apply the zoom lock there: the entry-time
    // policy runs before document.write and a pinch recognizer created by
    // the document commit escapes it (4.3.34 field report: pinch still
    // zoomed). Fire-and-forget; load_seq=None + current doc_gen.
    #[cfg(target_os = "ios")]
    {
        use std::sync::atomic::Ordering;
        let doc_gen = ios_scroll_policy::DOC_GEN.load(Ordering::SeqCst);
        let app2 = _app.clone();
        tauri::async_runtime::spawn(async move {
            apply_ios_input_policy(&app2, false, "omta-ready", "page", None, doc_gen).await;
        });
    }
    let runtime = runtime.inner().clone();
    // Page-level binding (codex round-3/round-4 review, same as the desktop
    // omta_ready): the health check must be proved by the reporting WebView's
    // OWN serve record, snapshotted ONCE at receive time so a report the
    // updater lock makes wait cannot pick up a record a later load earned.
    let report = runtime.capture_ready_report(MOBILE_OMTA_WEBVIEW_REPORTER);
    tokio::task::spawn_blocking(move || {
        for _ in 0..20 {
            match runtime.mark_ready(&version, Some(&report))? {
                omtn_shell::ReadyOutcome::Committed(rotated_pin) => {
                    #[cfg(any(target_os = "android", target_os = "ios"))]
                    if let Some(rotated_pin) = rotated_pin {
                        let _guard = omta_config_write_lock();
                        let current = omtn_shell::validate_update_config(
                            read_stored_omta_update_config()?,
                            None,
                            BUILTIN_OMTA_PUBKEY_B64,
                        )?;
                        // Rewrite ONLY the pin — the URL must keep its stored
                        // shape, or a default channel would freeze into
                        // storage the moment a rotation lands (same as
                        // omtn-desktop).
                        let stored_raw = read_stored_omta_update_config_raw()?;
                        let validated = omtn_shell::validate_update_config(
                            omtn_shell::OmtaUpdateConfig {
                                update_enabled: current.update_enabled,
                                manifest_url: stored_raw.manifest_url,
                                allow_http: current.allow_http,
                                pinned_pubkey_b64: Some(rotated_pin),
                            },
                            None,
                            BUILTIN_OMTA_PUBKEY_B64,
                        )?;
                        write_stored_omta_update_config(&validated)?;
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    let _ = rotated_pin;
                    tracing::info!(version, "omta reported ready");
                    return Ok(true);
                }
                omtn_shell::ReadyOutcome::NotHealthCheck => {
                    tracing::debug!(version, "omta ready: health check already settled");
                    return Ok(true);
                }
                omtn_shell::ReadyOutcome::SuppressedFallbackServe => {
                    // gitea#19 follow-up (same as the desktop omta_ready): the
                    // report did not come from a page served from active/ —
                    // nothing to commit. `true` stands the page down;
                    // the watchdog owns this window's outcome.
                    tracing::debug!(
                        version,
                        "omta ready suppressed: page not served from active"
                    );
                    return Ok(true);
                }
                omtn_shell::ReadyOutcome::Locked => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
        tracing::warn!(version, "omta ready deferred — health check still pending");
        Ok(false)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
/// General WebView navigation allowlist (issue #184 N7): only local app
/// content may render inside the omtn-android shell. `about:blank` (Tauri
/// bootstrap), the `tauri.localhost` local-assets origin, the
/// `tauri://localhost` custom scheme, and blob/data documents (CSP-sanctioned
/// previews) pass; every remote navigation is refused — remote pages belong
/// to the system browser via open_external_url, never to this WebView.
fn allows_local_android_navigation(nav_url: &url::Url) -> bool {
    if matches!(nav_url.as_str(), "about:blank" | "about:srcdoc") {
        return true;
    }
    match nav_url.scheme() {
        "http" | "https" => nav_url.host_str() == Some("tauri.localhost"),
        "tauri" => nav_url.host_str() == Some("localhost"),
        "blob" | "data" => true,
        _ => false,
    }
}

/// What the mobile WebView should do with a navigation attempt.
#[cfg(any(target_os = "android", target_os = "ios", test))]
#[derive(Debug, PartialEq, Eq)]
enum NavigationResolution {
    /// OAuth callback validated: navigate to the local return URL instead.
    ReturnToApp(url::Url),
    /// Refuse the navigation (OAuth-invalid callback shape, or the #184 N7
    /// local-content guard with no sign-in in flight).
    Reject,
    /// Let the WebView load `url`.
    Proceed,
}

/// Combined navigation policy for the mobile WebView. The OAuth judgment
/// runs FIRST and, while a sign-in is in flight, its `Allow` decision beats
/// the N7 guard: the provider consent page (accounts.google.com,
/// accounts.feishu.cn, …) is a legitimate remote navigation INSIDE this
/// WebView, and swallowing it regressed mobile OAuth sign-in completely
/// (6665c591 built the flow; the #184 N7 guard silently broke it on
/// 2026-08-30 — navigation to the authorize URL returned false before the
/// OAuth branch could ever allow it). Outside an in-flight sign-in the N7
/// rule stands: the WebView renders local app content only, and remote
/// pages belong to the system browser via open_external_url.
///
/// The second tuple element consumes the stored pending entry: a validated
/// callback (ReturnToApp) or an OAuth-invalid shape (Block) ends the flow;
/// an expired pending is consumed by the caller before this function even
/// grants the allowance. Proceed (local content or a live consent-page
/// navigation) always keeps the flow.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn resolve_webview_navigation(
    nav_url: &url::Url,
    pending: Option<&PendingOAuthCallback>,
) -> (NavigationResolution, bool) {
    // An expired pending no longer buys the consent-page allowance: it is
    // treated as absent AND consumed (the caller drops the stored entry).
    let mut consume = false;
    let live_pending = match pending {
        Some(p) if p.created_at.elapsed() < PENDING_OAUTH_TTL => Some(p),
        Some(_) => {
            consume = true;
            None
        }
        None => None,
    };
    match oauth_navigation_action(nav_url, live_pending) {
        OAuthNavigationAction::ReturnToApp(local_url) => {
            (NavigationResolution::ReturnToApp(local_url), true)
        }
        OAuthNavigationAction::Block => (NavigationResolution::Reject, true),
        OAuthNavigationAction::Allow => {
            if allows_local_android_navigation(nav_url) || live_pending.is_some() {
                (NavigationResolution::Proceed, consume)
            } else {
                (NavigationResolution::Reject, consume)
            }
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn oauth_navigation_action(
    nav_url: &url::Url,
    pending: Option<&PendingOAuthCallback>,
) -> OAuthNavigationAction {
    let Some(pending) = pending else {
        // No OAuth in flight: refuse direct navigations to the callback page
        // on either local origin (Android host is tauri.localhost; iOS is
        // scheme tauri + host localhost).
        let local = if cfg!(target_os = "ios") {
            nav_url.scheme() == "tauri" && nav_url.host_str() == Some("localhost")
        } else {
            nav_url.host_str() == Some("tauri.localhost")
        };
        return if local && nav_url.path().starts_with("/oauth-callback/") {
            OAuthNavigationAction::Block
        } else {
            OAuthNavigationAction::Allow
        };
    };
    let expected = &pending.callback_url;
    let exact = nav_url.scheme() == expected.scheme()
        && nav_url.host_str() == expected.host_str()
        && nav_url.port_or_known_default() == expected.port_or_known_default()
        && nav_url.path() == expected.path();
    if exact {
        let returned_state = nav_url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        if returned_state != pending.state {
            return OAuthNavigationAction::Block;
        }
        // DingTalk redirects with `authCode` instead of `code`.
        let code = nav_url
            .query_pairs()
            .find(|(key, _)| key == "code")
            .or_else(|| nav_url.query_pairs().find(|(key, _)| key == "authCode"))
            .map(|(_, value)| value.into_owned());
        let error = nav_url
            .query_pairs()
            .find(|(key, _)| key == "error")
            .map(|(_, value)| value.into_owned());
        if code.as_ref().is_some_and(|value| value.len() > 4096)
            || error.as_ref().is_some_and(|value| value.len() > 256)
            || (code.is_none() && error.is_none())
        {
            return OAuthNavigationAction::Block;
        }
        let mut local_url = url::Url::parse(&format!("{}/terminal.html", local_omta_origin()))
            .expect("static local OAuth return URL");
        if let Some(id) = &pending.profile_draft {
            local_url.query_pairs_mut().append_pair("profileLogin", "1").append_pair("profileDraft", id);
        }
        let mut fragment = url::form_urlencoded::Serializer::new(String::new());
        if let Some(code) = code {
            fragment.append_pair("oauth_code", &code);
            fragment.append_pair("oauth_state", &pending.state);
            fragment.append_pair("oauth_provider", &pending.provider_id);
            fragment.append_pair("oauth_purpose", &pending.purpose);
        } else if let Some(error) = error {
            fragment.append_pair("oauth_error", &error);
            if let Some(message) = nav_url
                .query_pairs()
                .find(|(key, _)| key == "error_description")
                .map(|(_, value)| value.into_owned())
                .filter(|value| value.len() <= 1024)
            {
                fragment.append_pair("message", &message);
            }
        }
        local_url.set_fragment(Some(&fragment.finish()));
        return OAuthNavigationAction::ReturnToApp(local_url);
    }

    let callback_like = (nav_url.host_str() == Some("tauri.localhost")
        && nav_url.path().starts_with("/oauth-callback/"))
        || (nav_url.origin() == expected.origin() && nav_url.path().contains("/oauth-callback/"));
    if callback_like {
        OAuthNavigationAction::Block
    } else {
        OAuthNavigationAction::Allow
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
fn prepare_oauth_callback(
    app: tauri::AppHandle,
    state: tauri::State<'_, PendingOAuthCallbackState>,
    callback_url: String,
    provider_id: String,
    state_nonce: String,
    purpose: String,
) -> Result<(), String> {
    if provider_id.is_empty()
        || provider_id.len() > 64
        || !provider_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err("invalid OAuth provider id".to_string());
    }
    if state_nonce.len() != 64 || !state_nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid OAuth state".to_string());
    }
    if !matches!(purpose.as_str(), "login" | "link") {
        return Err("invalid OAuth purpose".to_string());
    }
    let callback_url: url::Url = callback_url
        .parse()
        .map_err(|_| "invalid OAuth callback URL".to_string())?;
    if callback_url.scheme() != "https"
        || callback_url.host_str().is_none()
        || !callback_url.username().is_empty()
        || callback_url.password().is_some()
        || callback_url.query().is_some()
        || callback_url.fragment().is_some()
    {
        return Err("invalid OAuth callback URL".to_string());
    }
    let native_path = format!("/oauth-callback/{provider_id}");
    let is_private =
        callback_url.host_str() == Some("tauri.localhost") && callback_url.path() == native_path;
    let page = app.get_webview_window("main").ok_or("missing main window")?
        .url().map_err(|error| error.to_string())?;
    let draft = oauth_login_profile(&page, PROFILE_DRAFT.lock().unwrap().as_ref())?;
    let (profile_draft, saved) = match draft {
        Some((id, server)) => (Some(id), server),
        None => (None, crate::storage::get_secret(WEB_BASE_URL_KEY)
            .map_err(|error| error.to_string())?
            .and_then(|value| String::from_utf8(value).ok())
            .ok_or("OAuth server URL is not configured")?),
    };
    let saved: url::Url = saved
        .parse()
        .map_err(|_| "invalid saved OAuth server URL".to_string())?;
    if !is_private && callback_url.origin() != saved.origin() {
        return Err("OAuth callback URL does not match the configured server".to_string());
    }
    *state.0.lock().map_err(|_| "OAuth callback unavailable")? = Some(PendingOAuthCallback {
        callback_url,
        provider_id,
        state: state_nonce,
        profile_draft,
        purpose,
        created_at: std::time::Instant::now(),
    });
    Ok(())
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn validate_storage_bridge_key(key: &str) -> Result<(), String> {
    match key {
        WEB_BASE_URL_KEY => Ok(()),
        _ => Err(format!("storage key not allowed: {key}")),
    }
}

/// The storage bridge never DELETES the server root: a silent removal would
/// re-arm `storage_set`'s first-set fast path and bypass the #128 change
/// confirmation (#239 R5). Nothing legitimate calls this today; a future
/// reset flow must go through a sensitive-confirm gate instead.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn validate_storage_bridge_removal(key: &str) -> Result<(), String> {
    match key {
        WEB_BASE_URL_KEY => {
            Err("removing the server root via the storage bridge is not allowed".to_string())
        }
        _ => Err(format!("storage key not allowed: {key}")),
    }
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
async fn validate_storage_bridge_write(
    key: &str,
    value: &str,
    allow_dev_http: bool,
) -> Result<String, String> {
    validate_storage_bridge_key(key)?;
    match key {
        WEB_BASE_URL_KEY => crate::shell_config::validate_web_base_url(value, allow_dev_http).await,
        _ => unreachable!("validate_storage_bridge_key returned Ok for unknown key"),
    }
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
async fn resolve_saved_web_base_url(
    web_base_url: Option<&[u8]>,
    legacy_server_url: Option<&[u8]>,
    allow_dev_http: bool,
) -> Option<String> {
    if web_base_url.is_some() {
        return cached_web_base_url(web_base_url, allow_dev_http);
    }
    let saved = crate::onboarding::read_saved_web_base_url(None, legacy_server_url)?;
    // Stored configuration, not a page submission: its own (lenient) rule,
    // so an older build's value does not bounce the user back to onboarding
    // (codex round 3).
    crate::shell_config::migrate_legacy_web_base_url(&saved, allow_dev_http).await
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn storage_set(app: tauri::AppHandle, key: String, value: String) -> Result<(), String> {
    let value = validate_storage_bridge_write(&key, &value, cfg!(debug_assertions)).await?;
    // Issue #128: the server root is a trust anchor — changing an already
    // persisted value goes through the native confirmation gate.
    if key == WEB_BASE_URL_KEY {
        gate_web_base_url_change(&app, &value).await?;
    }
    tokio::task::spawn_blocking(move || {
        crate::storage::set_secret(&key, value.as_bytes()).map_err(|e| e.to_string())?;
        if key == WEB_BASE_URL_KEY {
            crate::storage::remove_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn storage_get(key: String) -> Result<Option<String>, String> {
    validate_storage_bridge_key(&key)?;
    tokio::task::spawn_blocking(move || crate::storage::get_secret(&key))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?
        .map(|b| String::from_utf8(b).map_err(|e| e.to_string()))
        .transpose()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn storage_remove(key: String) -> Result<(), String> {
    // #239 R5: refuse the trust-anchor key outright — see
    // `validate_storage_bridge_removal`.
    validate_storage_bridge_removal(&key)?;
    tokio::task::spawn_blocking(move || crate::storage::remove_secret(&key))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn storage_consume_notice() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(crate::storage::consume_notice)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

// ---------- Identity ----------

/// The legacy single-key pubkey getter (base64 raw key), now reading the
/// registry's DEFAULT key (B2-b step 6): the answer comes from the registry's
/// PUBLIC data — no private key load, so a locked container key still answers
/// its public half. Empty registry (pre-migration/fresh install) keeps the
/// historical pem behavior.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_get_pubkey(app: tauri::AppHandle) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let pem_path = data_dir.join("identity.pem");
        match crate::identity::registry_default_public_key_b64(&data_dir)? {
            Some(b64) => Ok(b64),
            None => {
                let id = crate::identity::load_or_generate(&pem_path).map_err(|e| e.to_string())?;
                Ok(id.public_key_b64())
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_get_pubkey(_app: tauri::AppHandle) -> Result<String, String> {
    Err("not supported on host".to_string())
}

/// The legacy single-key fingerprint getter (lowercase hex sha256 of the raw
/// public key), now computed LIVE from the registry's DEFAULT key (B2-b step
/// 6, contract b2b §5: the stored cache is a legacy-surface artifact that
/// registry mutations invalidate; the reader never trusts it again). Empty
/// registry keeps the historical pem behavior.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_fingerprint(app: tauri::AppHandle) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let pem_path = data_dir.join("identity.pem");
        match crate::identity::registry_default_fingerprint(&data_dir)? {
            Some(fp) => Ok(fp),
            None => {
                let id = crate::identity::load_or_generate(&pem_path).map_err(|e| e.to_string())?;
                Ok(id.fingerprint())
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_fingerprint(_app: tauri::AppHandle) -> Result<String, String> {
    Err("not supported on host".to_string())
}

// JS-compatible identity commands used by web/src/js/crypto.js. The browser
// path returns the public key in OpenSSH wire format ("ssh-ed25519 AAAA…")
// and signs raw bytes returning raw 64-byte signatures, so the Tauri bridge
// matches that shape rather than the base64-in/base64-out identity_* pair.

/// The multi-key registry view — the omta capability probe anchor (contract
/// b2b §3): on older omtn the command is absent and the invoke rejects,
/// which omta reads as "multi-key not available" (never a version probe).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_key_registry(
    app: tauri::AppHandle,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_key_registry() -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Unlock a passphrase-protected key into its in-process slot (contract b2b
/// §1.3/§3): resolve the target through the same snapshot validation the
/// sign/pubkey commands use, decrypt the container, cache the signing key,
/// return the SSH public-key line. Error semantics are the stable codes omta
/// classifies — `passphrase_invalid` (retryable: wrong passphrase or
/// ciphertext damage), `key_file_invalid` (NOT retryable: structure/marker
/// damage), plus the keyRef guards (`identity_context_required` /
/// `identity_binding_changed`). The whole decrypt — Argon2id included — runs
/// on spawn_blocking (omts #210 budget precedent; nothing KDF-class on the
/// async runtime threads).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn unlock_identity(
    app: tauri::AppHandle,
    passphrase: String,
    key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<String, String> {
    // codex r3-n: wrap the passphrase THE MOMENT it enters the command —
    // before the fallible `app_data_dir()` — so an early return still wipes
    // it. (The IPC JSON buffer the frontend deserialized it from is outside
    // our reach — this covers everything we hold.)
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        // codex P1-1: resolve → decrypt → slot publish under ONE guard —
        // the pre-unlock snapshot cannot go stale mid-decrypt.
        let unlocked = crate::identity::unlock_target_guarded(
            &data_dir,
            &data_dir.join("identity.pem"),
            key_ref.as_ref(),
            &passphrase,
            crate::identity::global_slots(),
        )?;
        // issue #16 W5-09 (codex r1): a successful unlock is the one moment a
        // protected container can be PROVEN — hand the proven passphrase to
        // the retirement scan, best-effort (any doubt keeps the pem). The
        // pem-exists gate keeps the steady state (no legacy pem) at one stat.
        let pem_path = data_dir.join("identity.pem");
        if pem_path.exists() {
            match crate::identity_keystore::retire_legacy_identity_pem_unlocked(
                &data_dir,
                &pem_path,
                &passphrase,
            ) {
                Ok(crate::identity_keystore::RetirementOutcome::Removed) => {
                    tracing::info!("identity: legacy identity.pem retired after unlock");
                }
                Ok(crate::identity_keystore::RetirementOutcome::Kept(why)) => {
                    tracing::debug!("identity: legacy identity.pem kept: {why}");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("identity: legacy identity.pem kept: {e}"),
            }
        }
        Ok(unlocked)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn unlock_identity(
    _app: tauri::AppHandle,
    _passphrase: String,
    _key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<String, String> {
    Err("not supported on host".to_string())
}

/// Best-effort context about a key for the unlock prompt (contract b2b §3;
/// desktop parity — read-only, never prompts, succeeds while the key is
/// locked). `path` is the registry COMMENT (mobile has no path concept,
/// b2b §2 裁决③), alongside the SSH fingerprint and the encrypted/unlocked
/// state.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn get_identity_key_info(
    app: tauri::AppHandle,
    key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<crate::identity::IdentityKeyInfo, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::get_identity_key_info(
            &data_dir,
            &data_dir.join("identity.pem"),
            key_ref.as_ref(),
            crate::identity::global_slots(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn get_identity_key_info(
    _app: tauri::AppHandle,
    _key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<crate::identity::IdentityKeyInfo, String> {
    Err("not supported on host".to_string())
}

/// Payload-free refresh signal after a SUCCESSFUL registry mutation —
/// windows re-query `identity_key_registry` and re-validate their snapshots
/// (omta crypto.js already listens; desktop eb9af66 semantics, all windows).
/// Timeliness only: the native version checks remain the security boundary.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn notify_identity_registry_changed(app: &tauri::AppHandle) {
    let _ = tauri::Emitter::emit(app, "identity-registry-changed", ());
}

/// Bind (scope, device) to a registered key (contract b2b §3). The confirm
/// surface is the system dialog in THIS invocation (single window; the
/// export/reset confirm_dialog precedent) showing the complete old→new
/// transition; the apply re-reads the registry under the identity-store
/// write lock and refuses on ANY drift from what the approval described
/// (P1-1: a concurrent invoke or a background migration may have moved it
/// while the dialog was open).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_device_binding_set(
    app: tauri::AppHandle,
    scope: String,
    device_id: String,
    key_id: String,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let (plan, message) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let store = crate::identity::registry_snapshot(&data_dir)?;
        let plan = crate::identity::plan_binding_set(&store, &scope, &device_id, &key_id)?;
        let message = crate::identity::binding_set_dialog_message(
            &plan,
            confirm_dialog::system_prefers_chinese(),
        );
        Ok((plan, message))
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("更改设备密钥绑定", message)
    } else {
        confirm_dialog::DialogConfirm::en("Change device key binding", message)
    };
    if !confirm_dialog::confirm(&app, cfg).await? {
        return Err("identity binding change was declined".to_string());
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || crate::identity::apply_binding_set(&data_dir, &plan))
        .await
        .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_device_binding_set(
    _app: tauri::AppHandle,
    _scope: String,
    _device_id: String,
    _key_id: String,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Remove the (scope, device) binding — the device returns to following the
/// default key. Nothing bound = no-op: no dialog, no mutation, no broadcast
/// (desktop parity). Same confirm/write-lock discipline as the set.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_device_binding_clear(
    app: tauri::AppHandle,
    scope: String,
    device_id: String,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let planned = tokio::task::spawn_blocking(move || -> Result<Option<_>, String> {
        let store = crate::identity::registry_snapshot(&data_dir)?;
        match crate::identity::plan_binding_clear(&store, &scope, &device_id)? {
            None => Ok(None),
            Some(plan) => {
                let message = crate::identity::binding_clear_dialog_message(
                    &plan,
                    confirm_dialog::system_prefers_chinese(),
                );
                Ok(Some((plan, message)))
            }
        }
    })
    .await
    .map_err(|e| e.to_string())??;
    let Some((plan, message)) = planned else {
        // No-op: paint the current view without a dialog or a broadcast.
        let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        return tokio::task::spawn_blocking(move || {
            crate::identity::registry_view(&data_dir, crate::identity::global_slots())
        })
        .await
        .map_err(|e| e.to_string())?;
    };
    let zh = confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("解除设备密钥绑定", message)
    } else {
        confirm_dialog::DialogConfirm::en("Remove device key binding", message)
    };
    if !confirm_dialog::confirm(&app, cfg).await? {
        return Err("identity binding change was declined".to_string());
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || crate::identity::apply_binding_clear(&data_dir, &plan))
        .await
        .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_device_binding_clear(
    _app: tauri::AppHandle,
    _scope: String,
    _device_id: String,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Switch the global default key (contract b2b §3/§4 全局默认切换 — every
/// follow device is affected, hence the same confirm class). `key_id: None`
/// re-roots to the single-key implicit state. Same-call confirm + write-lock
/// re-read discipline as the binding commands.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_default_key_set(
    app: tauri::AppHandle,
    key_id: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let (plan, message) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let store = crate::identity::registry_snapshot(&data_dir)?;
        let plan = crate::identity::plan_default_key_set(&store, key_id.as_deref())?;
        let message = crate::identity::default_key_dialog_message(
            &plan,
            confirm_dialog::system_prefers_chinese(),
        );
        Ok((plan, message))
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("更改全局默认密钥", message)
    } else {
        confirm_dialog::DialogConfirm::en("Change default identity key", message)
    };
    if !confirm_dialog::confirm(&app, cfg).await? {
        return Err("identity default key change was declined".to_string());
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        crate::identity::apply_default_key_set(&data_dir, &plan)?;
        // Contract b2b §5: a default switch must invalidate the legacy
        // single-key fingerprint cache.
        invalidate_identity_fingerprint_cache();
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_default_key_set(
    _app: tauri::AppHandle,
    _key_id: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Generate a new key (contract b2b §3): `protect: {passphrase}` seals a
/// container with no dialog (adding a key re-roots nothing);
/// `protect: {noneExplicit: true}` stores plaintext and MUST pass the
/// unprotected-confirmation dialog (the `identity_unprotected_confirm`
/// precedent — no new confirm kind). Plan → dialog → apply (write-lock +
/// re-read + single atomic write) → broadcast + fingerprint-cache
/// invalidation (the generated key can be the first/implicit default).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_key_generate(
    app: tauri::AppHandle,
    comment: Option<String>,
    protect: crate::identity::ProtectParams,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let (plan, message) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let plan = crate::identity::plan_key_generate(
            &data_dir,
            &data_dir.join("identity.pem"),
            comment.as_deref(),
            &protect,
        )?;
        let message = plan.needs_confirm.then(|| {
            crate::identity_dialog::key_generate_dialog_message(
                &plan.fingerprint,
                confirm_dialog::system_prefers_chinese(),
            )
        });
        Ok((plan, message))
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Some(message) = message {
        let zh = confirm_dialog::system_prefers_chinese();
        let cfg = if zh {
            confirm_dialog::DialogConfirm::zh("生成无保护密钥", message)
        } else {
            confirm_dialog::DialogConfirm::en("Generate unprotected key", message)
        };
        if !confirm_dialog::confirm(&app, cfg).await? {
            return Err("identity key generation was declined".to_string());
        }
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::apply_key_generate(&data_dir, &data_dir.join("identity.pem"), &plan)
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    invalidate_identity_fingerprint_cache();
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_key_generate(
    _app: tauri::AppHandle,
    _comment: Option<String>,
    _protect: crate::identity::ProtectParams,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Import a private key as a NEW key (never overwrite, contract b2b §3): the
/// imported key's keyId + fingerprint are shown for approval BEFORE anything
/// is registered; the same-public-key re-import is refused. `protect`
/// defaults to plaintext when omitted — the dialog carries the unprotected
/// warning. Shared with `import_identity_private_jwk {asNewKey:true}`.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_key_import(
    app: tauri::AppHandle,
    pem_or_jwk: String,
    comment: Option<String>,
    protect: Option<crate::identity::ProtectParams>,
    passphrase: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    run_identity_key_import(&app, pem_or_jwk, comment, protect, passphrase).await
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_key_import(
    _app: tauri::AppHandle,
    _pem_or_jwk: String,
    _comment: Option<String>,
    _protect: Option<crate::identity::ProtectParams>,
    _passphrase: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// The import flow shared by `identity_key_import` and the legacy JWK
/// import's `asNewKey` arm: plan (parse + dup-check + fingerprint) → the
/// fingerprint dialog → apply → broadcast + cache invalidation. `passphrase`
/// only unseals an encrypted OpenSSH arm at parse time.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn run_identity_key_import(
    app: &tauri::AppHandle,
    pem_or_jwk: String,
    comment: Option<String>,
    protect: Option<crate::identity::ProtectParams>,
    passphrase: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let (plan, message) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let plan = crate::identity::plan_key_import(
            &data_dir,
            &data_dir.join("identity.pem"),
            &pem_or_jwk,
            comment.as_deref(),
            protect.as_ref(),
            passphrase.as_deref(),
        )?;
        let message = crate::identity_dialog::key_import_dialog_message(
            &plan,
            confirm_dialog::system_prefers_chinese(),
        );
        Ok((plan, message))
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("导入新密钥", message)
    } else {
        confirm_dialog::DialogConfirm::en("Import new key", message)
    };
    if !confirm_dialog::confirm(app, cfg).await? {
        return Err("identity key import was declined".to_string());
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::apply_key_import(&data_dir, &data_dir.join("identity.pem"), &plan)
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(app);
    invalidate_identity_fingerprint_cache();
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Remove a registered key (contract b2b §3): refused while any device
/// binding references it or while it is the effective default (explicit or
/// implicit lone); the confirmation kind is `identity-key-remove` (a
/// trust-anchor destruction — the confirm-dialog flow, the kind is the
/// omtn-confirm registration). Apply = registry removal + key file deletion
/// + unlock-slot eviction, then broadcast + cache invalidation.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_key_remove(
    app: tauri::AppHandle,
    key_id: String,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let (plan, message) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let store = crate::identity::registry_snapshot(&data_dir)?;
        let plan = crate::identity::plan_key_remove(&store, &key_id)?;
        let message = crate::identity_dialog::key_remove_dialog_message(
            &plan,
            confirm_dialog::system_prefers_chinese(),
        );
        Ok((plan, message))
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("删除密钥", message)
    } else {
        confirm_dialog::DialogConfirm::en("Remove key", message)
    };
    if !confirm_dialog::confirm(&app, cfg).await? {
        return Err("identity key removal was declined".to_string());
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::apply_key_remove(
            &data_dir,
            &data_dir.join("identity.pem"),
            &plan,
            crate::identity::global_slots(),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    invalidate_identity_fingerprint_cache();
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_key_remove(
    _app: tauri::AppHandle,
    _key_id: String,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Rename a registered key's display comment (issue #13): display-only —
/// no dialog (not a trust-anchor mutation), no version bump (snapshots
/// stay valid). Broadcast so open windows repaint the name.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_key_set_comment(
    app: tauri::AppHandle,
    key_id: String,
    comment: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let plan = tokio::task::spawn_blocking(move || {
        let store = crate::identity::registry_snapshot(&data_dir)?;
        crate::identity::plan_key_set_comment(&store, &key_id, comment.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::apply_key_set_comment(&data_dir, &plan)
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_key_set_comment(
    _app: tauri::AppHandle,
    _key_id: String,
    _comment: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

/// Add / change / remove a key's passphrase protection (contract b2b §3):
/// sealing (or rotating) strengthens and needs no dialog — but the current
/// passphrase must be proven while the key is already a container;
/// stripping is a downgrade on an existing trust anchor and passes the
/// `identity-key-protection-off` confirmation. Stripping an already-plaintext
/// key is a no-op (no dialog, no broadcast). The LOCAL protection passphrase
/// is independent of any omta-side BACKUP envelope passphrase.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn identity_key_set_protection(
    app: tauri::AppHandle,
    key_id: String,
    protect: crate::identity::ProtectParams,
    current_passphrase: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let current_for_apply = current_passphrase.clone();
    let planned = tokio::task::spawn_blocking(move || -> Result<Option<_>, String> {
        let store = crate::identity::registry_snapshot(&data_dir)?;
        match crate::identity::plan_key_set_protection(
            &data_dir,
            &store,
            &key_id,
            &protect,
            current_passphrase.as_deref(),
        )? {
            None => Ok(None),
            Some(plan) => {
                let message = match &plan.change {
                    crate::identity::ProtectionChange::Strip => {
                        Some(crate::identity_dialog::key_protection_off_dialog_message(
                            &plan,
                            confirm_dialog::system_prefers_chinese(),
                        ))
                    }
                    crate::identity::ProtectionChange::Seal { .. } => None,
                };
                Ok(Some((plan, message)))
            }
        }
    })
    .await
    .map_err(|e| e.to_string())??;
    let Some((plan, message)) = planned else {
        // Already plaintext: paint the current view, no dialog, no broadcast.
        let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        return tokio::task::spawn_blocking(move || {
            crate::identity::registry_view(&data_dir, crate::identity::global_slots())
        })
        .await
        .map_err(|e| e.to_string())?;
    };
    if let Some(message) = message {
        let zh = confirm_dialog::system_prefers_chinese();
        let cfg = if zh {
            confirm_dialog::DialogConfirm::zh("移除口令保护", message)
        } else {
            confirm_dialog::DialogConfirm::en("Remove passphrase protection", message)
        };
        if !confirm_dialog::confirm(&app, cfg).await? {
            return Err("identity protection change was declined".to_string());
        }
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::apply_key_set_protection(&data_dir, &plan, current_for_apply.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    invalidate_identity_fingerprint_cache();
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        crate::identity::registry_view(&data_dir, crate::identity::global_slots())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn identity_key_set_protection(
    _app: tauri::AppHandle,
    _key_id: String,
    _protect: crate::identity::ProtectParams,
    _current_passphrase: Option<String>,
) -> Result<crate::identity::RegistryView, String> {
    Err("not supported on host".to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn get_identity_pubkey_ssh(
    app: tauri::AppHandle,
    key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        // B2-b step 3: resolve the target from the keystore registry — a
        // device keyRef goes through the snapshot validation (stable codes
        // identity_binding_changed / identity_key_not_found /
        // identity_context_required reach omta verbatim); no keyRef keeps
        // the legacy single-key behavior (post-migration: the lone
        // registered key; pre-migration/fresh install: the pem path).
        let (target, id) = crate::identity::resolve_and_load(
            &data_dir,
            &data_dir.join("identity.pem"),
            key_ref.as_ref(),
            crate::identity::global_slots(),
        )?;
        // B2-b step 6: the trailing comment is PER KEY (the resolved
        // target's), with the legacy single-key comment as read-side fallback.
        let key_id = crate::identity::target_key_id(&target);
        Ok(with_identity_comment_for(
            &key_id,
            crate::identity_keystore::pubkey_ssh_line(&id),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn get_identity_pubkey_ssh(
    _app: tauri::AppHandle,
    _key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<String, String> {
    Err("not supported on host".to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn sign_with_identity(
    app: tauri::AppHandle,
    data: Vec<u8>,
    key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<Vec<u8>, String> {
    // Issue #182 follow-up, narrowed 2026-09-04: only authorize-pubkey
    // intents need a native confirmation (trust-anchor class, #178). Rename
    // intents sign directly — omta is trusted as an OTA-verified bundle, and
    // the omta-level gesture red line still pins which page paths submit
    // renames. The automatic E2E protocol (AUTH challenge, rekey) carries no
    // domain tag and signs directly.
    //
    // The confirm surface is the system dialog (see confirm_dialog): the
    // user approves THESE bytes in THIS invocation and the signature returns
    // to the same call — the old navigate-and-arm-slot round trip stranded
    // every retry (fresh nonce → digest mismatch → re-confirm forever) and
    // reloaded omta mid-workflow.
    let authorize_intent =
        omt_common::identity_sign_gate::is_authorize_pubkey_intent_message(&data);
    // B2-b step 3 (gitea#5): a keyRef-carrying authorize intent names its
    // TARGET key in the dialog. Resolve first from the registry's PUBLIC
    // data (no private key is touched before approval) and refuse up front
    // on the stable codes (identity_context_required /
    // identity_binding_changed / identity_key_not_found) instead of offering
    // an approval that could not be applied. The no-keyRef legacy path keeps
    // its current wording and behavior.
    // SAR P3-4: resolve BEFORE the approval dialog for keyRef-less calls
    // too — bindings present means the context-free call would die at the
    // sign stage anyway; refusing pre-dialog saves the user an approval
    // that can never succeed. The resolved target also feeds the dialog's
    // signing-key fingerprint line and the post-dialog drift pin below.
    let pre_gate_target: Option<crate::identity::TargetKey> = if authorize_intent {
        let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let kr = key_ref.clone();
        Some(
            tokio::task::spawn_blocking(move || crate::identity::resolve_target(&dir, kr.as_ref()))
                .await
                .map_err(|e| e.to_string())??,
        )
    } else {
        None
    };
    if authorize_intent {
        let zh = confirm_dialog::system_prefers_chinese();
        let summary = omt_common::identity_sign_gate::describe_authorize_pubkey_intent(&data);
        let mut message = match (zh, summary) {
            (true, Some(summary)) => format!("是否授权以下公钥？\n\n{summary}"),
            (true, None) => {
                "收到无法解析的授权请求，内容不可信，建议拒绝。".to_string()
            }
            (false, Some(summary)) => {
                format!("Authorize this public key?\n\n{summary}")
            }
            (false, None) => {
                "The authorize request could not be parsed and may be untrustworthy — consider denying.".to_string()
            }
        };
        // The dialog names the key that will actually sign (gitea#5 B2-b).
        if let Some(crate::identity::TargetKey::Registered(entry)) = &pre_gate_target {
            let fingerprint = crate::identity::entry_fingerprint(entry)?;
            message = if zh {
                format!("{message}\n\n签名密钥指纹：{fingerprint}")
            } else {
                format!("{message}\n\nSigning key fingerprint: {fingerprint}")
            };
        }
        let cfg = if zh {
            confirm_dialog::DialogConfirm::zh("授权公钥", message)
        } else {
            confirm_dialog::DialogConfirm::en("Authorize public key", message)
        };
        let approved = confirm_dialog::confirm(&app, cfg).await?;
        if !approved {
            return Err("identity signing was declined".to_string());
        }
    }
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        // codex P1-1: the §2 store lock stays held from snapshot validation
        // through the signature itself — no binding/default mutation can
        // slip between the check and the sign (b2a §1.2 sign-time snapshot).
        let guarded = crate::identity::resolve_and_load_guarded(
            &data_dir,
            &data_dir.join("identity.pem"),
            key_ref.as_ref(),
            crate::identity::global_slots(),
        )?;
        // The approval named a specific target: the signature must come from
        // THAT key. The re-resolution runs after the dialog (arbitrary user
        // think-time), so pin the keyId and refuse on drift. Registry
        // mutations (binding set/clear/default) apply under the store write
        // lock with re-read validation (B2-b step 4); the snapshot checks
        // here remain the sign path's security boundary.
        if let Some(pre) = &pre_gate_target {
            let pre_id = crate::identity::target_key_id(pre);
            let post_id = crate::identity::target_key_id(&guarded.target);
            if post_id != pre_id {
                return Err(crate::error::identity_error(
                    crate::error::IDENTITY_BINDING_CHANGED,
                    "the effective identity changed while the confirmation was open — retry",
                ));
            }
        }
        Ok(guarded.identity.sign(&data).to_vec())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn sign_with_identity(
    _app: tauri::AppHandle,
    _data: Vec<u8>,
    _key_ref: Option<crate::identity::KeyRefParams>,
) -> Result<Vec<u8>, String> {
    Err("not supported on host".to_string())
}

/// Reset the identity key (issue #184 N8 — the destructive trust-anchor
/// class, always behind the native confirmation). B2-b step 6 semantics
/// (裁决②): in the registry world this resets the DEFAULT key (refused while
/// a device binding still references it; the dialog lists the impact scope),
/// the empty-registry world keeps the historical pem regeneration.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn reset_identity(app: tauri::AppHandle) -> Result<String, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let (plan, message) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let plan = crate::identity::plan_reset_identity(&data_dir, &data_dir.join("identity.pem"))?;
        let message =
            crate::identity_dialog::reset_dialog_message(&plan, confirm_dialog::system_prefers_chinese());
        Ok((plan, message))
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = confirm_dialog::system_prefers_chinese();
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("重置身份密钥", message)
    } else {
        confirm_dialog::DialogConfirm::en("Reset identity key", message)
    };
    if !confirm_dialog::confirm(&app, cfg).await? {
        return Err("identity reset was declined".to_string());
    }

    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let new_line = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let fresh = crate::identity::apply_reset_identity(
            &data_dir,
            &data_dir.join("identity.pem"),
            &plan,
            crate::identity::global_slots(),
        )?;
        // Contract b2b §5: the effective identity moved (or the pem was
        // regenerated) — the legacy fingerprint cache must never outlive it.
        invalidate_identity_fingerprint_cache();
        let key_id = crate::identity_keystore::key_id_of(&fresh);
        let comment_key_id = match plan.target {
            crate::identity::ResetPlanTarget::LegacyPem => "",
            crate::identity::ResetPlanTarget::DefaultKey { .. } => &key_id,
        };
        Ok(with_identity_comment_for(
            comment_key_id,
            crate::identity_keystore::pubkey_ssh_line(&fresh),
        ))
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    Ok(new_line)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn reset_identity(_app: tauri::AppHandle) -> Result<String, String> {
    Err("not supported on host".to_string())
}

/// Set/clear the identity comment (B2-b step 6, contract b2b §5: stored PER
/// KEY at `identity_comment:<keyId>` for the registry's DEFAULT key; the
/// legacy single-key key remains for the empty-registry pem target). The
/// comment is the trailing field of an authorized_keys line, so it must not
/// break out of that line.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn set_identity_comment(app: tauri::AppHandle, comment: String) -> Result<(), String> {
    let trimmed = comment.trim();
    if trimmed.chars().any(|c| c == '\n' || c == '\r') {
        return Err("identity comment must not contain newlines".to_string());
    }
    if trimmed.chars().count() > 128 {
        return Err("identity comment too long".to_string());
    }
    let to_store: Option<Vec<u8>> = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.as_bytes().to_vec())
    };
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        // The follower (explicit default / lone entry) is the target; an
        // empty registry addresses the legacy pem's key.
        let store = crate::identity::registry_snapshot(&data_dir)?;
        let target = crate::identity_registry::follower_key_id(&store).unwrap_or_default();
        let key = crate::identity::identity_comment_storage_key(&target);
        match to_store {
            None => crate::storage::remove_secret(&key).map_err(|e| e.to_string()),
            Some(bytes) => crate::storage::set_secret(&key, &bytes).map_err(|e| e.to_string()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn set_identity_comment(_app: tauri::AppHandle, _comment: String) -> Result<(), String> {
    Err("not supported on host".to_string())
}

/// Validate an import and retain its exact key in native memory until the
/// user approves it. ConfirmView exposes only the public fingerprint.
/// Legacy confirm-page path only: the dialog flow applies the import in the
/// originating invocation (confirm_dialog).
#[cfg(any(target_os = "android", target_os = "ios", test))]
#[allow(dead_code)]
fn prepare_identity_import(
    store: &omtn_confirm::ConfirmStore,
    root: &std::path::Path,
    jwk: serde_json::Value,
    comment: Option<String>,
) -> Result<String, String> {
    let identity =
        crate::identity::Identity::from_webcrypto_jwk(&jwk).map_err(|e| e.to_string())?;
    let comment = comment.map(|value| value.trim().to_string());
    if let Some(value) = &comment {
        if value.contains(['\n', '\r']) || value.chars().count() > 128 {
            return Err("omt-import:comment".to_string());
        }
    }
    let expected_token =
        crate::identity::ImportExpectation::current(root, &root.join("identity.pem"))
            .map_err(|e| e.to_string())?
            .to_token();
    store
        .prepare(
            Some("current key"),
            "imported key",
            omtn_confirm::ConfirmRequest {
                kind: "import-identity".to_string(),
                title: "settings_identity_import_confirm_title".to_string(),
                message: "settings_identity_import_native_desc".to_string(),
                fields: vec![omtn_confirm::ConfirmField {
                    label: "settings_identity_import_fingerprint".to_string(),
                    value: identity.ssh_fingerprint(),
                    value_is_key: false,
                }],
            },
            serde_json::json!({
                "jwk": jwk,
                "comment": comment,
                "return_path": "terminal.html",
                // codex P1-2: the replace-target at dialog time; the
                // resolver-side apply validates it under the §2 lock.
                "expected_default": expected_token,
            }),
        )?
        .ok_or_else(|| "key import requires confirmation".to_string())
}

/// Apply the payload already bound to the consumed native confirmation.
/// B2-b step 6: the replace-global semantics routes through
/// `apply_import_replace` — in the registry world the DEFAULT key is
/// replaced (refused while bound, reset's refusal), the empty-registry world
/// keeps the historical pem replacement.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn apply_identity_import(
    root: &std::path::Path,
    pem_path: &std::path::Path,
    payload: &serde_json::Value,
) -> Result<crate::identity::Identity, String> {
    let identity = crate::identity::Identity::from_webcrypto_jwk(&payload["jwk"])
        .map_err(|e| e.to_string())?;
    let expected = crate::identity::ImportExpectation::from_token(&payload["expected_default"])
        .map_err(|e| e.to_string())?;
    crate::identity::apply_import_replace(
        root,
        pem_path,
        &identity,
        crate::identity::global_slots(),
        &expected,
    )
    .map_err(|e| e.to_string())?;
    Ok(identity)
}

/// The import's three-state comment apply (codex r3 P2-5) against the
/// replaced key pair: `None` keeps the previous key's comment (carried over
/// to the new keyId), empty removes it, non-empty stores it. The old key's
/// per-key comment is dropped — the key is gone. The legacy pem arm keeps
/// the historical global-key behavior.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn apply_import_comment(
    outcome: &crate::identity::ImportReplaceOutcome,
    comment: Option<&str>,
) -> Result<(), String> {
    match outcome {
        crate::identity::ImportReplaceOutcome::LegacyPem => match comment {
            None => Ok(()), // keep whatever is stored
            Some("") => {
                crate::storage::remove_secret(IDENTITY_COMMENT_KEY).map_err(|e| e.to_string())
            }
            Some(value) => crate::storage::set_secret(IDENTITY_COMMENT_KEY, value.as_bytes())
                .map_err(|e| e.to_string()),
        },
        crate::identity::ImportReplaceOutcome::ReplacedDefault {
            old_key_id,
            new_key_id,
        } => {
            let carried = match comment {
                None => stored_identity_comment_for(old_key_id),
                Some("") => None,
                Some(value) => Some(value.to_string()),
            };
            match &carried {
                Some(value) => {
                    crate::storage::set_secret(
                        &crate::identity::identity_comment_storage_key(new_key_id),
                        value.as_bytes(),
                    )
                    .map_err(|e| e.to_string())?;
                }
                None => {
                    crate::storage::remove_secret(&crate::identity::identity_comment_storage_key(
                        new_key_id,
                    ))
                    .map_err(|e| e.to_string())?;
                }
            }
            // The old key is gone — its per-key comment must not linger.
            let _ = crate::storage::remove_secret(&crate::identity::identity_comment_storage_key(
                old_key_id,
            ));
            Ok(())
        }
    }
}

/// The confirm surface is the system dialog (see confirm_dialog): validate
/// and fingerprint the key first, show the fingerprint for approval, then
/// apply inline — the old navigate-and-resolve round trip forced the apply
/// into `native_confirm_resolve` because the navigating window destroyed the
/// invoking page. That page path is retained only for older omtn builds.
///
/// B2-b step 6 `asNewKey` (contract b2b §3): `true` imports the key as a NEW
/// key through the `identity_key_import` flow; the default (absent/false)
/// keeps the replace-global semantics for the legacy omta pages — in the
/// registry world that replaces the DEFAULT key (with reset's bound-refusal).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn import_identity_private_jwk(
    app: tauri::AppHandle,
    jwk: serde_json::Value,
    comment: Option<String>,
    as_new_key: Option<bool>,
) -> Result<(), String> {
    let comment = comment.map(|value| value.trim().to_string());
    if let Some(value) = &comment {
        if value.contains(['\n', '\r']) || value.chars().count() > 128 {
            return Err("omt-import:comment".to_string());
        }
    }
    if as_new_key == Some(true) {
        // The asNewKey arm: same fingerprint dialog + never-overwrite
        // semantics as `identity_key_import`; the RegistryView return shape
        // collapses to () for this command's legacy callers.
        run_identity_key_import(&app, jwk.to_string(), comment, None, None).await?;
        return Ok(());
    }
    // Validate before asking: a bad key must fail without a dialog.
    let fingerprint = crate::identity::Identity::from_webcrypto_jwk(&jwk)
        .map_err(|e| e.to_string())?
        .ssh_fingerprint();
    // codex P1-2: capture what the replace-target IS before the dialog —
    // the apply under the §2 lock refuses if the world moved mid-dialog.
    let data_dir_pre = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let expected = tokio::task::spawn_blocking(move || {
        crate::identity::ImportExpectation::current(
            &data_dir_pre,
            &data_dir_pre.join("identity.pem"),
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let zh = confirm_dialog::system_prefers_chinese();
    let message = if zh {
        format!("要导入此身份私钥吗？当前密钥将被替换。\n\n指纹：{fingerprint}")
    } else {
        format!(
            "Import this identity private key? The current key will be replaced.\n\nFingerprint: {fingerprint}"
        )
    };
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("导入身份私钥", message)
    } else {
        confirm_dialog::DialogConfirm::en("Import identity key", message)
    };
    let approved = confirm_dialog::confirm(&app, cfg).await?;
    if !approved {
        return Err("identity import was declined".to_string());
    }
    // Same effects the confirm resolver applied (fingerprint + comment
    // bookkeeping included) — now in the surviving invocation. The comment
    // keeps the resolver's THREE-state semantics (codex r3 P2-5): not
    // provided → keep the stored comment, empty → remove it, non-empty →
    // store it. Storage failures propagate instead of being swallowed.
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let payload = serde_json::json!({ "jwk": jwk, "comment": comment });
        let outcome = {
            let identity = crate::identity::Identity::from_webcrypto_jwk(&payload["jwk"])
                .map_err(|e| e.to_string())?;
            crate::identity::apply_import_replace(
                &data_dir,
                &data_dir.join("identity.pem"),
                &identity,
                crate::identity::global_slots(),
                &expected,
            )
            .map_err(|e| e.to_string())?
        };
        // Contract b2b §5: the effective identity may have moved.
        invalidate_identity_fingerprint_cache();
        apply_import_comment(&outcome, payload["comment"].as_str())?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    notify_identity_registry_changed(&app);
    Ok(())
}

// Export hands the PRIVATE KEY to the renderer; a
// compromised page could silently exfiltrate it. It is therefore gated on a
// native confirmation (issue #178 R8): the first call navigates to the
// native confirm page (destroying the invoking page context) and fails;
// after the user approves, `native_confirm_resolve` arms a single-use,
// short-lived approval so the re-invoked export can complete.
//
// B2-b step 6 (contract b2b §3): the optional `keyId` picks WHICH registered
// key to export; the dialog names that key's fingerprint. Without it the
// DEFAULT key exports (post-migration: the registered default; the legacy
// pem arm is unchanged). A locked container key refuses `passphrase_required`
// BEFORE the dialog; the LOCAL protection passphrase and any omta-side
// BACKUP envelope passphrase are independent semantics (this command returns
// the raw JWK, unsealed).
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn export_identity_private_jwk(
    app: tauri::AppHandle,
    purpose: String,
    key_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let purpose = validate_export_purpose(&purpose)?;
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let key_id_for_apply = key_id.clone();
    let (target, fingerprint) = tokio::task::spawn_blocking(move || {
        crate::identity::plan_export(
            &data_dir,
            &data_dir.join("identity.pem"),
            key_id.as_deref(),
            crate::identity::global_slots(),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    let zh = confirm_dialog::system_prefers_chinese();
    let message = if zh {
        format!("确要将私钥导出到页面吗？\n\n用途：{purpose}\n密钥指纹：{fingerprint}")
    } else {
        format!(
            "Export the private key to the page?\n\nPurpose: {purpose}\nKey fingerprint: {fingerprint}"
        )
    };
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("导出身份私钥", message)
    } else {
        confirm_dialog::DialogConfirm::en("Export identity key", message)
    };
    let approved = confirm_dialog::confirm(&app, cfg).await?;
    if !approved {
        return Err("identity export was declined".to_string());
    }
    // Trade-off kept explicit (codex r2 P1-3): unlike the old navigate-away
    // flow, the invoking page survives to receive the JWK. The dialog keeps
    // the #178 gesture boundary — the page cannot click it — and the export
    // is bound to THIS invocation; a compromised page still needs a human to
    // approve what the dialog shows. The apply re-resolves and pins the
    // keyId the dialog's fingerprint described (drift → refusal).
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let id = crate::identity::load_export_target(
            &data_dir,
            &data_dir.join("identity.pem"),
            key_id_for_apply.as_deref(),
            &target,
            crate::identity::global_slots(),
        )?;
        Ok(id.to_webcrypto_jwk())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// How long an approved export confirmation lets the (re-invoked) export
/// command return the JWK. Single-use and short: one approval = one export,
/// and a stale approval must not become a standing exfiltration window.
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) const EXPORT_IDENTITY_APPROVAL_TTL_SECS: u64 = 120;

/// Single-slot approval memo armed by `native_confirm_resolve` after the user
/// approves an export, consumed by `export_identity_private_jwk`. Slot (not a
/// queue): a newer approval replaces an unconsumed older one — no growth.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn export_approval_store() -> &'static std::sync::Mutex<Option<std::time::Instant>> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Pure freshness decision, split out so tests can pin the TTL boundary.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn export_approval_is_fresh(approved_at: Option<std::time::Instant>) -> bool {
    approved_at.is_some_and(|at| {
        at.elapsed() < std::time::Duration::from_secs(EXPORT_IDENTITY_APPROVAL_TTL_SECS)
    })
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn grant_export_approval() {
    *export_approval_store().lock().unwrap() = Some(std::time::Instant::now());
}

/// Consume a live approval. Burns it even if the caller later fails to load
/// the identity — a failed export must not leave a second free export armed.
/// Legacy confirm-page path only: the dialog flow returns the JWK in the
/// originating invocation (confirm_dialog) and never consults the slot.
#[cfg(any(target_os = "android", target_os = "ios", test))]
#[allow(dead_code)]
fn take_fresh_export_approval() -> bool {
    let mut slot = export_approval_store().lock().unwrap();
    let fresh = export_approval_is_fresh(*slot);
    *slot = None;
    fresh
}

/// Same single-slot pattern as the export approval, but for the
/// identity-intent-sign gate in `sign_with_identity`: `native_confirm_resolve`
/// arms it after the user approves, the re-invoked sign consumes it. One
/// approval = one intent signature; a stale one must not sign anything.
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) const INTENT_SIGN_APPROVAL_TTL_SECS: u64 = 120;

/// The approval is bound to the exact payload the user saw: prepare stores
/// the intent's sha256 in the pending payload, resolve arms the slot with
/// it, and the re-invoked sign only consumes the slot when its bytes hash
/// to the same value — otherwise it must ask again (the legitimate retry
/// mints a fresh nonce, so it re-confirms; a compromised page cannot spend
/// the approval on different bytes than the ones displayed).
/// Minimal hex decoder (mirrors identity.rs's encode — the crate avoids
/// the `hex` dependency on purpose). Only compiled for the real target:
/// its sole caller (native_confirm_resolve's identity-intent-sign arm) is
/// cfg(android), so a cfg(test) copy would be dead code on host builds.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    let s = s.as_bytes();
    if !s.len().is_multiple_of(2) {
        return Err("odd length".to_string());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            let hi = (s[i] as char).to_digit(16).ok_or("bad hex digit")?;
            let lo = (s[i + 1] as char).to_digit(16).ok_or("bad hex digit")?;
            Ok((hi * 16 + lo) as u8)
        })
        .collect()
}

/// (granted-at, sha256 of the approved intent bytes).
#[cfg(any(target_os = "android", target_os = "ios", test))]
type IntentSignApproval = (std::time::Instant, [u8; 32]);

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn intent_sign_approval_store() -> &'static std::sync::Mutex<Option<IntentSignApproval>> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<Option<IntentSignApproval>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
fn grant_intent_sign_approval(payload_sha256: [u8; 32]) {
    *intent_sign_approval_store().lock().unwrap() =
        Some((std::time::Instant::now(), payload_sha256));
}

/// Consume a live approval for EXACTLY these bytes. Burns a stale or
/// mismatched slot without granting — a mismatch must not let a second,
/// unshown payload ride on one approval.
/// Legacy confirm-page path only: the dialog flow signs in the originating
/// invocation (confirm_dialog) and never consults the slot.
#[cfg(any(target_os = "android", target_os = "ios", test))]
#[allow(dead_code)]
fn take_fresh_intent_sign_approval(data: &[u8]) -> bool {
    use sha2::Digest;
    let mut slot = intent_sign_approval_store().lock().unwrap();
    let fresh = slot.is_some_and(|(at, expected)| {
        at.elapsed() < std::time::Duration::from_secs(INTENT_SIGN_APPROVAL_TTL_SECS)
            && expected == <[u8; 32]>::from(sha2::Sha256::digest(data))
    });
    *slot = None;
    fresh
}

/// The renderer-supplied purpose line shown on the native confirm page.
/// Advisory context only — the native title/message above name the
/// operation, so a lying purpose cannot rebrand the export.
#[cfg(any(target_os = "android", target_os = "ios", test))]
fn validate_export_purpose(purpose: &str) -> Result<String, String> {
    const MAX: usize = 200;
    let trimmed = purpose.trim();
    if trimmed.is_empty() {
        return Err("export purpose must not be empty".to_string());
    }
    if trimmed.len() > MAX {
        return Err(format!("export purpose too long (max {MAX} bytes)"));
    }
    Ok(trimmed.to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn export_identity_private_jwk(
    _app: tauri::AppHandle,
    _purpose: String,
    _key_id: Option<String>,
) -> Result<serde_json::Value, String> {
    Err("not supported on host".to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn import_identity_private_jwk(
    _app: tauri::AppHandle,
    _jwk: serde_json::Value,
    _comment: Option<String>,
    _as_new_key: Option<bool>,
) -> Result<(), String> {
    Err("not supported on host".to_string())
}

// ---------- Onboarding ----------

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn onboarding_is_complete() -> Result<bool, String> {
    let (web_base_url, legacy_server_url) = tokio::task::spawn_blocking(|| {
        let web_base_url =
            crate::storage::get_secret(WEB_BASE_URL_KEY).map_err(|e| e.to_string())?;
        let legacy_server_url =
            crate::storage::get_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
        Ok::<(Option<Vec<u8>>, Option<Vec<u8>>), String>((web_base_url, legacy_server_url))
    })
    .await
    .map_err(|e| e.to_string())??;
    let resolved = resolve_saved_web_base_url(
        web_base_url.as_deref(),
        legacy_server_url.as_deref(),
        cfg!(debug_assertions),
    )
    .await;
    if resolved.is_some() && (web_base_url.is_none() || legacy_server_url.is_some()) {
        let migrated = resolved.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(url) = migrated {
                crate::storage::set_secret(WEB_BASE_URL_KEY, url.as_bytes())
                    .map_err(|e| e.to_string())?;
            }
            crate::storage::remove_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| e.to_string())??;
    }
    if resolved.is_some() {
        return Ok(true);
    }
    let has_local = tokio::task::spawn_blocking(|| {
        Ok::<bool, String>(!local_devices::load()?.is_empty())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(has_local)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn onboarding_is_complete() -> Result<bool, String> {
    Err("not supported on host".to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn confirm_store() -> &'static omtn_confirm::ConfirmStore {
    static STORE: std::sync::OnceLock<omtn_confirm::ConfirmStore> = std::sync::OnceLock::new();
    STORE.get_or_init(omtn_confirm::ConfirmStore::new)
}

// navigate_to_confirm was removed with the confirm-page round trip: sensitive
// confirmations now run as system dialogs in the invoking invocation
// (confirm_dialog). `native-confirm.html` + native_confirm_lookup/resolve
// stay registered untouched — OTA-updated omta on older omtn builds still
// renders that page against its own shell.

#[cfg(any(target_os = "android", target_os = "ios"))]
fn read_saved_web_base_url_sync() -> Result<Option<String>, String> {
    let web_base_url = crate::storage::get_secret(WEB_BASE_URL_KEY).map_err(|e| e.to_string())?;
    let legacy_server_url =
        crate::storage::get_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
    Ok(crate::onboarding::read_saved_web_base_url(
        web_base_url.as_deref(),
        legacy_server_url.as_deref(),
    ))
}

/// Shared gate for changing an already-persisted server root (issue #128).
/// First-time setup and unchanged values apply directly (the caller's own
/// write path); a REAL change asks over the system dialog (confirm_dialog)
/// and on approval just returns Ok — the caller's existing write then lands
/// once, in one place (codex r3 P2-6: the gate writing too caused double
/// writes and interleaving hazards). Declined is an error.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn gate_web_base_url_change(app: &tauri::AppHandle, normalized: &str) -> Result<(), String> {
    let existing = tokio::task::spawn_blocking(read_saved_web_base_url_sync)
        .await
        .map_err(|e| e.to_string())??;
    if existing.is_none() || existing.as_deref() == Some(normalized) {
        return Ok(());
    }
    let zh = confirm_dialog::system_prefers_chinese();
    let message = if zh {
        format!(
            "要更改服务器地址吗？\n\n当前：{}\n新地址：{normalized}",
            existing.clone().unwrap_or_else(|| "（未设置）".to_string())
        )
    } else {
        format!(
            "Change the server address?\n\nCurrent: {}\nNew: {normalized}",
            existing.as_deref().unwrap_or("(not set)")
        )
    };
    let cfg = if zh {
        confirm_dialog::DialogConfirm::zh("更改服务器地址", message)
    } else {
        confirm_dialog::DialogConfirm::en("Change server address", message)
    };
    if !confirm_dialog::confirm(app, cfg).await? {
        return Err("server url change was declined".to_string());
    }
    Ok(())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn native_confirm_lookup(token: String) -> Result<Option<omtn_confirm::ConfirmView>, String> {
    Ok(confirm_store().lookup(&token))
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn native_confirm_resolve(
    app: tauri::AppHandle,
    token: String,
    approve: bool,
) -> Result<(), String> {
    let resolved = confirm_store().resolve(&token, approve)?;
    let Some(resolved) = resolved else {
        return Ok(());
    };
    let return_path = resolved.payload["return_path"]
        .as_str()
        .unwrap_or("terminal.html")
        .to_string();
    // Apply, then ALWAYS navigate back — a failure must never strand the user
    // on the (already-consumed) confirmation page.
    let apply_result: Result<(), String> = if resolved.approved {
        match resolved.kind.as_str() {
            "server-url-change" => {
                let url = resolved.payload["url"]
                    .as_str()
                    .ok_or_else(|| "missing url in pending server change".to_string());
                match url {
                    Err(e) => Err(e),
                    // The URL was reachability-validated at prepare time; on
                    // resolve only re-normalize (no second network probe — a
                    // transient hiccup must not consume the approval).
                    Ok(url) => {
                        let normalized = crate::shell_config::normalize_web_base_url(
                            url,
                            cfg!(debug_assertions),
                        );
                        match normalized {
                            Err(e) => Err(e),
                            Ok(normalized) => {
                                let previous =
                                    tokio::task::spawn_blocking(read_saved_web_base_url_sync)
                                        .await
                                        .map_err(|e| e.to_string())
                                        .and_then(|r| r);
                                let write = tokio::task::spawn_blocking(move || {
                                    crate::storage::set_secret(
                                        WEB_BASE_URL_KEY,
                                        normalized.as_bytes(),
                                    )
                                    .map_err(|e| e.to_string())?;
                                    crate::storage::remove_secret(LEGACY_SERVER_URL_KEY)
                                        .map_err(|e| e.to_string())?;
                                    Ok::<(), String>(())
                                })
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|r| r);
                                if let Ok(Some(previous)) = previous {
                                    tracing::info!(
                                        from = %previous,
                                        "omtn: server root changed via native confirmation"
                                    );
                                }
                                write
                            }
                        }
                    }
                }
            }
            "omta-update-channel-change" => {
                let config: Result<omtn_shell::OmtaUpdateConfig, String> =
                    serde_json::from_value(resolved.payload["config"].clone())
                        .map_err(|e| e.to_string());
                match config {
                    Err(e) => Err(e),
                    Ok(config) => tokio::task::spawn_blocking(move || {
                        // Serialized against the ungated direct-apply path so
                        // it cannot interleave with this just-approved change.
                        let _guard = omta_config_write_lock();
                        let current = omtn_shell::validate_update_config(
                            read_stored_omta_update_config()?,
                            None,
                            BUILTIN_OMTA_PUBKEY_B64,
                        )?;
                        let validated = omtn_shell::validate_update_config(
                            config,
                            current.pinned_pubkey_b64.as_deref(),
                            BUILTIN_OMTA_PUBKEY_B64,
                        )?;
                        write_stored_omta_update_config(&validated)?;
                        Ok::<(), String>(())
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
                }
            }
            "export-identity" => {
                // Nothing persistent to apply: arm the single-use approval so
                // the export the user approved can complete after the
                // invoking page reloads (see export_identity_private_jwk).
                grant_export_approval();
                Ok(())
            }
            "import-identity" => {
                let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
                let payload = resolved.payload.clone();
                tokio::task::spawn_blocking(move || {
                    let outcome = {
                        let identity =
                            crate::identity::Identity::from_webcrypto_jwk(&payload["jwk"])
                                .map_err(|e| e.to_string())?;
                        crate::identity::apply_import_replace(
                            &data_dir,
                            &data_dir.join("identity.pem"),
                            &identity,
                            crate::identity::global_slots(),
                            &crate::identity::ImportExpectation::from_token(
                                &payload["expected_default"],
                            )
                            .map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?
                    };
                    invalidate_identity_fingerprint_cache();
                    apply_import_comment(&outcome, payload["comment"].as_str())?;
                    Ok::<(), String>(())
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result)
            }
            "identity-intent-sign" => {
                // Arm the single-use signing approval bound to the payload
                // the user just approved, so the re-invoked
                // sign_with_identity can complete — and only for those
                // bytes (see take_fresh_intent_sign_approval).
                let hex_str = resolved.payload["intent_sha256"].as_str().ok_or_else(|| {
                    "identity-intent-sign: pending payload lacks intent_sha256".to_string()
                })?;
                let digest = decode_hex(hex_str)
                    .map_err(|e| format!("identity-intent-sign: bad intent_sha256: {e}"))?;
                let payload_sha256: [u8; 32] = digest.try_into().map_err(|_| {
                    "identity-intent-sign: intent_sha256 must be 32 bytes".to_string()
                })?;
                grant_intent_sign_approval(payload_sha256);
                Ok(())
            }
            #[cfg(feature = "agent")]
            "agent-secret-store" => {
                // Arm the single-use approval bound to the exact change the
                // user approved, so the re-invoked agent_secret_set /
                // agent_secret_remove completes — and only for that change
                // (see take_fresh_agent_secret_approval).
                let action = resolved.payload["action"].as_str().ok_or_else(|| {
                    "agent-secret-store: pending payload lacks action".to_string()
                })?;
                let name = resolved.payload["name"]
                    .as_str()
                    .ok_or_else(|| "agent-secret-store: pending payload lacks name".to_string())?;
                let value = resolved.payload["value"].as_str();
                let origins: Vec<String> = resolved.payload["allowedOrigins"]
                    .as_array()
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let digest =
                    crate::agent::agent_secret_change_digest(action, name, value, &origins);
                crate::agent::grant_agent_secret_approval(digest);
                Ok(())
            }
            other => Err(format!("unknown confirmation kind: {other}")),
        }
    } else {
        Ok(())
    };
    resolved.report(apply_result.clone());
    // Return to the app surface the change was requested from.
    if let Some(window) = app.get_webview_window("main") {
        if let Ok(target) = url::Url::parse(&format!("{}/{return_path}", local_omta_origin())) {
            let _ = window.navigate(target);
        }
    }
    apply_result
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn onboarding_validate_server_url(
    app: tauri::AppHandle,
    url: String,
    defer_profile: Option<bool>,
    legacy_token: Option<String>,
    alias: Option<String>,
) -> Result<Option<String>, String> {
    let normalized =
        crate::shell_config::validate_web_base_url(&url, cfg!(debug_assertions)).await?;
    let clean_alias = alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 128 && !s.chars().any(char::is_control))
        .map(str::to_owned);
    if defer_profile == Some(true) {
        let current = app.get_webview_window("main").and_then(|window| window.url().ok());
        if !current.is_some_and(|url| url.path().ends_with("/onboarding.html")) {
            return Err("open Add Profile before starting sign-in".into());
        }
        let zh = confirm_dialog::system_prefers_chinese();
        let prompt = if zh {
            confirm_dialog::DialogConfirm::zh("添加账号配置", format!("在此设备上添加 {normalized} 的账号配置？"))
        } else {
            confirm_dialog::DialogConfirm::en("Add account profile", format!("Add an account profile for {normalized} on this device?"))
        };
        if !confirm_dialog::confirm(&app, prompt).await? {
            return Err("cancelled by user".into());
        }
        if let Some(token) = legacy_token {
            workspace_profiles::stash_legacy_auth(token)?;
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        *PROFILE_DRAFT.lock().unwrap() = Some((id.clone(), normalized, clean_alias));
        return Ok(Some(id));
    }
    gate_web_base_url_change(&app, &normalized).await?;
    tokio::task::spawn_blocking(move || {
        crate::storage::set_secret(WEB_BASE_URL_KEY, normalized.as_bytes())
            .map_err(|e| e.to_string())?;
        crate::storage::remove_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
        Ok::<Option<String>, String>(None)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn onboarding_validate_server_url(
    _url: String,
    _defer_profile: Option<bool>,
    _legacy_token: Option<String>,
    _alias: Option<String>,
) -> Result<Option<String>, String> {
    Err("not supported on host".to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn onboarding_get_server_url(app: tauri::AppHandle) -> Result<Option<String>, String> {
    if let Some(draft) = profile_login_url(&app) {
        return Ok(Some(draft));
    }
    let (web_base_url, legacy_server_url) = tokio::task::spawn_blocking(|| {
        let web_base_url =
            crate::storage::get_secret(WEB_BASE_URL_KEY).map_err(|e| e.to_string())?;
        let legacy_server_url =
            crate::storage::get_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
        Ok::<(Option<Vec<u8>>, Option<Vec<u8>>), String>((web_base_url, legacy_server_url))
    })
    .await
    .map_err(|e| e.to_string())??;
    let resolved = resolve_saved_web_base_url(
        web_base_url.as_deref(),
        legacy_server_url.as_deref(),
        cfg!(debug_assertions),
    )
    .await;
    if resolved.is_some() && (web_base_url.is_none() || legacy_server_url.is_some()) {
        let migrated = resolved.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(url) = migrated {
                crate::storage::set_secret(WEB_BASE_URL_KEY, url.as_bytes())
                    .map_err(|e| e.to_string())?;
            }
            crate::storage::remove_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| e.to_string())??;
    }
    Ok(resolved)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn onboarding_get_server_url() -> Result<Option<String>, String> {
    Ok(None)
}

fn mobile_legacy_account_url() -> Option<String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    { saved_web_base_url() }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    { None }
}

fn remove_mobile_legacy_account() -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        workspace_profiles::forget_legacy_auth()?;
        crate::storage::remove_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
        crate::storage::remove_secret(WEB_BASE_URL_KEY).map_err(|e| e.to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    { Err("profile storage is available on mobile only".into()) }
}

#[tauri::command]
async fn mobile_profile_finish(
    app: tauri::AppHandle, draft_id: String, token: Option<String>,
) -> Result<(), String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    { let _ = (app, draft_id, token); Err("not supported on host".into()) }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let server = profile_login_url(&app).ok_or("profile sign-in expired")?;
        let verified = match token.as_deref() {
            Some(token) => Some(workspace_profiles::verify_account(&server, token).await?),
            None => None,
        };
        if profile_login_url(&app).as_deref() != Some(server.as_str()) {
            return Err("profile sign-in expired".into());
        }
        let mut draft = PROFILE_DRAFT.lock().unwrap();
        let alias = match draft.as_ref() {
            Some((id, url, alias)) if id == &draft_id && url == &server => alias.clone(),
            _ => return Err("profile sign-in expired".into()),
        };
        if let (Some(token), Some((user_id, username, role))) = (token, verified) {
            workspace_profiles::save_account(
                format!("acct_{draft_id}"),
                server,
                token,
                user_id,
                &username,
                role,
                alias,
            )?;
        }
        *draft = None;
        Ok(())
    }
}

/// issue #16 (codex round 4): the legacy server root that waits for the
/// user's edit — a backfill for the onboarding form and nothing else (see
/// `shell_config::pending_legacy_server_url`). Reads storage, sends no
/// request, writes nothing; the root becomes current only through
/// `onboarding_validate_server_url`.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
async fn onboarding_get_pending_server_url() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(|| {
        let web_base_url =
            crate::storage::get_secret(WEB_BASE_URL_KEY).map_err(|e| e.to_string())?;
        let legacy_server_url =
            crate::storage::get_secret(LEGACY_SERVER_URL_KEY).map_err(|e| e.to_string())?;
        Ok::<Option<String>, String>(crate::shell_config::pending_legacy_server_url(
            web_base_url.as_deref(),
            legacy_server_url.as_deref(),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
async fn onboarding_get_pending_server_url() -> Result<Option<String>, String> {
    Ok(None)
}

#[tauri::command]
fn write_debug_log(msg: String) {
    tracing::info!(target: "omtn_android::web_debug", "{}", msg);
}

#[cfg(test)]
mod tests {
    #[test]
    fn play_updater_rejects_http_even_for_persisted_opt_in() {
        assert!(!super::update_allow_http(true, true));
        assert!(!super::update_allow_http(false, true));
        assert!(super::update_allow_http(true, false));
        assert!(!super::update_allow_http(false, false));
    }

    use super::*;
    use std::io::{Read, Write};

    /// gitea#14 parity with omtn-desktop (6e24145): the zero-config omta
    /// channel is the official GitHub releases channel — the full literal is
    /// asserted here (not compared against the constant) so a typo in the
    /// constant can never slip through a test that only mirrors it.
    /// Issue #2: every entry serve must pass through the CSP connect-src
    /// pinning choke point — an XSS in the served page may otherwise
    /// exfiltrate over fetch/XHR/WS to arbitrary origins (the static policy
    /// keeps the https:/wss: wildcards before origin pinning). Parity with
    /// omtn-desktop's test of the same name; the rewrite itself has its own
    /// unit tests in omtn_shell.rs, and the static policy shape is pinned by
    /// scripts/check-csp-policy.py.
    #[test]
    fn omta_load_entry_pins_csp_connect_src() {
        let source = include_str!("lib.rs");
        // The anchor is assembled at runtime so this test's own source never
        // contains the literal — split().nth(1) then lands on the real
        // function body (this crate's real fn precedes the test module),
        // cut at the next top-level fn.
        let anchor = ["fn ", "omta_load_", "entry("].concat();
        let body = source
            .split(anchor.as_str())
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("omta_load_entry should be defined");
        // Comment lines are dropped so a doc comment naming the function
        // cannot satisfy the assert (codex review: it used to).
        let code_lines: Vec<&str> = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code_lines
                .iter()
                .any(|line| line.contains("omtn_shell::pin_entry_csp_connect_src(")),
            "omta_load_entry must call omtn_shell::pin_entry_csp_connect_src on \
             the served HTML and use the result — removing the call reopens \
             the XSS exfiltration channel tracked in issue #2"
        );
    }

    #[test]
    fn omta_zero_config_channel_defaults_to_github_releases() {
        assert_eq!(
            DEFAULT_OMTA_MANIFEST_URL,
            "https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json"
        );
        let config = read_stored_omta_update_config_from(Default::default()).unwrap();
        assert_eq!(
            config.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        // There is no dual-channel fallback: a shell that never stored a
        // channel still has one (the default), never "no channel".
        assert!(config.manifest_url.is_some());
    }

    // omta_update_channel_validate's pure candidate resolution (mobile
    // custom-mirror verify). Pin/URL fallback semantics mirror the desktop
    // command; the tests run on host via the cfg(test) split.
    fn pin_b64(bytes: &[u8; 32]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn omta_validate_candidate_blank_pin_keeps_current_pin() {
        let current = omtn_shell::OmtaUpdateConfig {
            update_enabled: true,
            manifest_url: Some("https://current.test/omta-update.json".into()),
            allow_http: false,
            pinned_pubkey_b64: Some(pin_b64(&[3_u8; 32])),
        };
        // Absent AND blank both keep the current pin — blank must not
        // verify against a different key than a save would keep.
        for blank in [None, Some("   ")] {
            let view = omta_validate_candidate(
                Some("https://poc.test/omta-update.json"),
                blank,
                None,
                &current,
            )
            .unwrap();
            assert_eq!(
                view.pinned_pubkey_b64.as_deref(),
                current.pinned_pubkey_b64.as_deref()
            );
            assert_eq!(
                view.manifest_url.as_deref(),
                Some("https://poc.test/omta-update.json")
            );
            assert!(view.pubkey_fingerprint.is_some());
        }
    }

    #[test]
    fn omta_validate_candidate_explicit_pin_and_default_url() {
        let current = omtn_shell::OmtaUpdateConfig {
            update_enabled: true,
            manifest_url: Some("https://current.test/omta-update.json".into()),
            allow_http: false,
            pinned_pubkey_b64: Some(pin_b64(&[3_u8; 32])),
        };
        let pin = pin_b64(&[7_u8; 32]);
        let view = omta_validate_candidate(None, Some(pin.as_str()), None, &current).unwrap();
        // Absent URL falls back to the default channel; the explicit pin
        // wins over the current one.
        assert_eq!(
            view.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert_eq!(view.pinned_pubkey_b64.as_deref(), Some(pin.as_str()));

        // A malformed pin is rejected before any network touch.
        let err = omta_validate_candidate(None, Some("not-base64!!"), None, &current).unwrap_err();
        assert!(err.contains("base64"), "{err}");
    }

    #[test]
    fn omta_validate_candidate_http_requires_allow_http() {
        let current = omtn_shell::OmtaUpdateConfig::default();
        let err = omta_validate_candidate(
            Some("http://poc.test/omta-update.json"),
            None,
            None,
            &current,
        )
        .unwrap_err();
        assert!(err.contains("allow_http"), "{err}");
        // The candidate's own allow_http unlocks it (the mirror-add UI
        // supplies this for loopback http bases).
        assert!(omta_validate_candidate(
            Some("http://poc.test/omta-update.json"),
            None,
            Some(true),
            &current
        )
        .is_ok());
    }

    /// An explicitly stored URL — the pre-gitea#14 server dist shape
    /// included — always wins over the default, so existing installs keep
    /// their channel. Blank/whitespace means "never configured".
    #[test]
    fn omta_explicit_channel_wins_over_the_default() {
        for explicit in [
            "https://omt.example.com/omt/dist/omta-update.json",
            "https://gitea.example.com/oh-my-term/release-omta/releases/download/stable/omta-update.json",
        ] {
            let config = read_stored_omta_update_config_from(omtn_shell::OmtaUpdateConfig {
                manifest_url: Some(explicit.to_string()),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(config.manifest_url.as_deref(), Some(explicit));
        }
        for blank in [None, Some(""), Some("   ")] {
            let config = read_stored_omta_update_config_from(omtn_shell::OmtaUpdateConfig {
                manifest_url: blank.map(str::to_string),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(
                config.manifest_url.as_deref(),
                Some(DEFAULT_OMTA_MANIFEST_URL)
            );
        }
        // A padded explicit URL is a real URL with the padding trimmed.
        let padded = read_stored_omta_update_config_from(omtn_shell::OmtaUpdateConfig {
            manifest_url: Some("  https://lan.example.com/omta-update.json ".to_string()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            padded.manifest_url.as_deref(),
            Some("https://lan.example.com/omta-update.json")
        );
    }

    /// A submit that just echoes the current default URL — exactly what the
    /// settings form produces when the user only flips another toggle — must
    /// not re-root the default into storage: normalize it back to "follow"
    /// (None, persisted as null). Any other value is a real channel decision
    /// and flows through the confirm gate unchanged.
    #[test]
    fn omta_submit_echoing_default_url_normalizes_to_follow() {
        let stored_raw = omtn_shell::OmtaUpdateConfig::default();
        let prepared = prepare_submitted_channel(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some(DEFAULT_OMTA_MANIFEST_URL.to_string()),
                ..Default::default()
            },
            &stored_raw,
            None,
        )
        .unwrap();
        assert_eq!(
            prepared.submitted.manifest_url, None,
            "echoed default stored as explicit"
        );
        // The gate view still presents the effective (default) channel.
        assert_eq!(
            prepared.gate_view.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        // A different URL is a decision and stays in the raw submission.
        let moved = prepare_submitted_channel(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some("https://lan.example.com/omta-update.json".into()),
                ..Default::default()
            },
            &stored_raw,
            None,
        )
        .unwrap();
        assert_eq!(
            moved.submitted.manifest_url.as_deref(),
            Some("https://lan.example.com/omta-update.json")
        );
        // With the default EXPLICITLY stored, re-submitting it must not
        // un-store it: the echo normalization is gated on "nothing explicit".
        let explicit_default = omtn_shell::OmtaUpdateConfig {
            manifest_url: Some(DEFAULT_OMTA_MANIFEST_URL.to_string()),
            ..Default::default()
        };
        let resubmitted = prepare_submitted_channel(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some(DEFAULT_OMTA_MANIFEST_URL.to_string()),
                ..Default::default()
            },
            &explicit_default,
            None,
        )
        .unwrap();
        assert_eq!(
            resubmitted.submitted.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
    }

    /// The gate compares EFFECTIVE channels, not storage shapes: a no-op save
    /// on the default channel must not ask for confirmation, while moving to
    /// another URL (or clearing an explicit one) must — and the trust root
    /// never resets silently, so an explicit pin rides along through the gate
    /// view (validate's incoming.or(previous) fallback).
    #[test]
    fn omta_channel_gate_compares_effective_channels_not_storage_shapes() {
        use omtn_shell::{update_channel_confirm_required, validate_update_config};
        let pin = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [3_u8; 32]);
        let current = validate_update_config(
            read_stored_omta_update_config_from(Default::default()).unwrap(),
            None,
            Some(pin.as_str()),
        )
        .unwrap();
        // Echoing the default (normalized to follow first) + flipping another
        // toggle: no channel move, no confirmation dialog.
        let noop = validated_gate_view(
            omtn_shell::OmtaUpdateConfig {
                update_enabled: true,
                manifest_url: Some(DEFAULT_OMTA_MANIFEST_URL.to_string()),
                ..Default::default()
            },
            &omtn_shell::OmtaUpdateConfig::default(),
            Some(pin.as_str()),
        );
        assert!(!update_channel_confirm_required(&current, &noop));
        // Moving to another HTTPS mirror with the same signing key applies
        // without confirmation; rotating the key still gates.
        let moved = validated_gate_view(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some("https://lan.example.com/omta-update.json".into()),
                ..Default::default()
            },
            &omtn_shell::OmtaUpdateConfig::default(),
            Some(pin.as_str()),
        );
        assert!(!update_channel_confirm_required(&current, &moved));
        let custom_pin =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [5_u8; 32]);
        let explicit_stored = omtn_shell::OmtaUpdateConfig {
            manifest_url: Some("https://lan.example.com/omta-update.json".into()),
            ..Default::default()
        };
        let explicit_current = validate_update_config(
            read_stored_omta_update_config_from(explicit_stored.clone()).unwrap(),
            None,
            Some(custom_pin.as_str()),
        )
        .unwrap();
        let cleared = validated_gate_view(
            omtn_shell::OmtaUpdateConfig::default(),
            &explicit_stored,
            Some(custom_pin.as_str()),
        );
        assert!(!update_channel_confirm_required(&explicit_current, &cleared));
        let rotated = validated_gate_view(
            omtn_shell::OmtaUpdateConfig {
                pinned_pubkey_b64: Some(pin.clone()),
                ..Default::default()
            },
            &explicit_stored,
            Some(custom_pin.as_str()),
        );
        assert!(update_channel_confirm_required(&explicit_current, &rotated));
        assert_eq!(
            cleared.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert_eq!(
            cleared.pinned_pubkey_b64.as_deref(),
            Some(custom_pin.as_str())
        );
        // The cleared PERSISTED shape keeps the raw submission (manifest_url
        // None → stored as null) — the default must never be frozen into
        // storage as if the user had typed it, and reading it back resolves
        // to the default.
        let cleared_raw = prepare_submitted_channel(
            omtn_shell::OmtaUpdateConfig::default(),
            &explicit_stored,
            Some(custom_pin.as_str()),
        )
        .unwrap()
        .submitted;
        assert_eq!(cleared_raw.manifest_url, None);
        assert_eq!(
            read_stored_omta_update_config_from(cleared_raw)
                .unwrap()
                .manifest_url
                .as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
    }

    /// The gate half of `omta_update_set_config`'s probe: normalize the
    /// submission, then validate it as its EFFECTIVE channel.
    fn validated_gate_view(
        submit: omtn_shell::OmtaUpdateConfig,
        stored_raw: &omtn_shell::OmtaUpdateConfig,
        previous_pin: Option<&str>,
    ) -> omtn_shell::OmtaUpdateConfigView {
        prepare_submitted_channel(submit, stored_raw, previous_pin)
            .unwrap()
            .gate_view
    }

    #[test]
    fn identity_import_applies_the_key_bound_to_confirmation_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("identity.pem");
        let old = identity::load_or_generate(&path).unwrap();
        // Production boot ordering: the boot hook migrates the pem into the
        // registry BEFORE any page command can prepare an import — the
        // codex P1-2 expectation is captured against the MIGRATED world.
        identity_keystore::migrate_legacy_identity_pem(dir.path(), &path).unwrap();
        let wanted = identity::Identity::generate();
        let other = identity::Identity::generate();
        let store = omtn_confirm::ConfirmStore::new();
        let token = prepare_identity_import(
            &store,
            dir.path(),
            wanted.to_webcrypto_jwk(),
            Some("laptop".into()),
        )
        .unwrap();
        let _other_token =
            prepare_identity_import(&store, dir.path(), other.to_webcrypto_jwk(), None).unwrap();

        assert_eq!(
            identity::load_or_generate(&path)
                .unwrap()
                .public_key_bytes(),
            old.public_key_bytes()
        );
        let view = serde_json::to_string(&store.lookup(&token).unwrap()).unwrap();
        assert!(view.contains(&wanted.ssh_fingerprint()));
        assert!(!view.contains(wanted.to_webcrypto_jwk()["d"].as_str().unwrap()));
        let resolved = store.resolve(&token, true).unwrap().unwrap();
        assert!(resolved.approved);
        assert_eq!(resolved.kind, "import-identity");
        // B2-b step 6: the pem was migrated in first, so the replace-global
        // arm replaces the REGISTRY DEFAULT with the imported key;
        // identity.pem stays as the read-only rollback anchor (b2b §4.5).
        let applied = apply_identity_import(dir.path(), &path, &resolved.payload).unwrap();
        assert_eq!(applied.public_key_bytes(), wanted.public_key_bytes());
        assert_eq!(
            identity::load_or_generate(&path)
                .unwrap()
                .public_key_bytes(),
            old.public_key_bytes(),
            "identity.pem is never rewritten by the registry-world import"
        );
        assert_eq!(
            identity::registry_default_fingerprint(dir.path())
                .unwrap()
                .unwrap(),
            wanted.fingerprint()
        );
        assert_eq!(resolved.payload["comment"], "laptop");
        assert!(store.resolve(&token, true).unwrap().is_none());
    }

    #[test]
    fn invalid_or_declined_identity_import_leaves_the_key_unchanged() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("identity.pem");
        let old = identity::load_or_generate(&path).unwrap();
        let store = omtn_confirm::ConfirmStore::new();
        assert!(prepare_identity_import(&store, dir.path(), serde_json::json!({}), None).is_err());
        let new = identity::Identity::generate().to_webcrypto_jwk();
        assert!(prepare_identity_import(
            &store,
            dir.path(),
            new.clone(),
            Some("bad\nlabel".into())
        )
        .is_err());
        let token = prepare_identity_import(&store, dir.path(), new, None).unwrap();
        let declined = store.resolve(&token, false).unwrap().unwrap();
        assert!(!declined.approved);
        assert!(store.resolve(&token, true).unwrap().is_none());
        assert_eq!(
            identity::load_or_generate(&path)
                .unwrap()
                .public_key_bytes(),
            old.public_key_bytes()
        );
    }

    mod pin_shape_under_test {
        include!("../pin_shape.rs");
    }

    /// Issue #184 N7: the WebView may only render local app content.
    #[test]
    fn navigation_guard_allows_only_local_content() {
        let local = |u: &str| allows_local_android_navigation(&url::Url::parse(u).unwrap());
        // Local app origin + bootstrap + sanctioned document schemes.
        assert!(local("http://tauri.localhost/terminal.html"));
        assert!(local("https://tauri.localhost/onboarding.html?edit=1"));
        assert!(local("about:blank"));
        assert!(local("about:srcdoc"));
        assert!(local("tauri://localhost"));
        assert!(local("blob:tauri.localhost/uuid"));
        // Everything remote is refused — remote pages open in the system
        // browser, never inside the shell WebView.
        assert!(!local("about:config"));
        assert!(!local("https://deploy.example.com/omt/"));
        assert!(!local("http://tauri.localhost.evil.com/"));
        assert!(!local("https://evil.com/omt/terminal.html"));
        assert!(!local("javascript:alert(1)"));
        assert!(!local("file:///data/local/tmp/x.html"));
        assert!(!local("intent://evil/#Intent"));
    }

    /// The #184 N7 guard must not swallow the OAuth consent-page navigation:
    /// while a sign-in is in flight, the provider authorize origin is a
    /// legitimate WebView navigation. Regression: c86c885a placed the guard
    /// before the OAuth judgment, so the authorize navigation was always
    /// refused and mobile OAuth sign-in went completely dead (2026-09-16
    /// AVD repro: tap sign-in → confirm → nothing happens).
    #[test]
    fn navigation_resolution_lets_oauth_consent_page_through() {
        let state = "ab".repeat(32);
        let pending = pending_oauth("https://tauri.localhost/oauth-callback/github", &state);
        let authorize: url::Url = "https://github.com/login/oauth/authorize?client_id=x"
            .parse()
            .unwrap();
        let google: url::Url = "https://accounts.google.com/o/oauth2/v2/auth?client_id=x"
            .parse()
            .unwrap();

        // In-flight sign-in: the consent page passes on either provider.
        assert_eq!(
            resolve_webview_navigation(&authorize, Some(&pending)),
            (NavigationResolution::Proceed, false)
        );
        assert_eq!(
            resolve_webview_navigation(&google, Some(&pending)),
            (NavigationResolution::Proceed, false)
        );

        // With NO sign-in in flight the same navigations stay blocked (N7).
        assert_eq!(
            resolve_webview_navigation(&authorize, None),
            (NavigationResolution::Reject, false)
        );
        assert_eq!(
            resolve_webview_navigation(&google, None),
            (NavigationResolution::Reject, false)
        );

        // Local content still passes without a sign-in.
        let local: url::Url = "http://tauri.localhost/terminal.html".parse().unwrap();
        assert_eq!(
            resolve_webview_navigation(&local, None),
            (NavigationResolution::Proceed, false)
        );

        // A validated callback still returns to the app, provider-free.
        let callback: url::Url =
            format!("https://tauri.localhost/oauth-callback/github?code=SECRET&state={state}")
                .parse()
                .unwrap();
        match resolve_webview_navigation(&callback, Some(&pending)) {
            (NavigationResolution::ReturnToApp(local_url), consume) => {
                assert!(consume, "callback must consume the pending entry");
                let fragment = local_url.fragment().unwrap_or_default();
                assert!(fragment.contains("oauth_code=SECRET"), "{fragment}");
            }
            other => panic!("expected local OAuth return, got {other:?}"),
        }

        // A callback-like navigation with a WRONG state is rejected AND
        // consumes the pending entry (the flow is compromised; the next
        // navigation must not inherit the allowance).
        let wrong_state = "ff".repeat(32);
        let wrong: url::Url = format!(
            "https://tauri.localhost/oauth-callback/github?code=SECRET&state={wrong_state}"
        )
        .parse()
        .unwrap();
        assert_eq!(
            resolve_webview_navigation(&wrong, Some(&pending)),
            (NavigationResolution::Reject, true)
        );

        // An EXPIRED pending must not keep the consent-page allowance: it is
        // treated as absent AND consumed so the stored entry cannot outlive
        // the sign-in window (PENDING_OAUTH_TTL).
        let mut expired = pending.clone();
        expired.created_at = std::time::Instant::now()
            .checked_sub(PENDING_OAUTH_TTL + std::time::Duration::from_secs(1))
            .expect("ttl+1s does not overflow Instant on this platform");
        assert!(expired.created_at.elapsed() >= PENDING_OAUTH_TTL);
        assert_eq!(
            resolve_webview_navigation(&authorize, Some(&expired)),
            (NavigationResolution::Reject, true)
        );
    }

    /// Issue #182: the release-pin shape guard must accept the canonical
    /// 44-char form (43 base64 chars + one '=' padding) — the first cut
    /// rejected the padding char and panicked on every production build.
    #[test]
    fn release_pin_shape_accepts_canonical_padding() {
        let ok = "APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA="; // 43 + '='
        assert!(pin_shape_under_test::release_pin_shape_error(ok).is_none());
    }

    #[test]
    fn release_pin_shape_rejects_common_paste_damage() {
        let check = pin_shape_under_test::release_pin_shape_error;
        assert!(check("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA").is_some());
        assert!(check("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVAB").is_some());
        assert!(check("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBo!A=").is_some());
        assert!(check(" APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=").is_some());
        assert!(check("").is_some());
    }

    // The patch constants are the build script's business; the tests below
    // only read the ones they need.
    #[allow(dead_code)]
    mod webview_client_patch_under_test {
        include!("../webview_client_patch.rs");
    }

    /// Verbatim excerpts of wry 0.57.0 `src/android/kotlin/
    /// RustWebViewClient.kt`: everything the external-app patch anchors on.
    const WRY_WEBVIEW_CLIENT_TEMPLATE: &str = r#"package com.ohmyterm.mobile.generated

import android.net.Uri
import android.webkit.*
import android.content.Context
import android.graphics.Bitmap

class RustWebViewClient(webView: RustWebView, context: Context): WebViewClient() {
    private var lastInterceptedUrl: Uri? = null
    private var pendingUrlRedirect: String? = null

    override fun shouldInterceptRequest(
        view: WebView,
        request: WebResourceRequest
    ): WebResourceResponse? {
        pendingUrlRedirect?.let {
            pendingUrlRedirect = null
            return null
        }
        lastInterceptedUrl = request.url
        return null
    }

    override fun shouldOverrideUrlLoading(
        view: WebView,
        request: WebResourceRequest
    ): Boolean {
        return Rust.shouldOverride((view as RustWebView).id, request.url.toString())
    }

    override fun onReceivedError(
        view: WebView,
        request: WebResourceRequest,
        error: WebResourceError
    ) {
        if (error.errorCode == ERROR_CONNECT && request.isForMainFrame && request.url != lastInterceptedUrl) {
            // prevent the default error page from showing
            view.stopLoading()
            view.loadUrl(request.url.toString())
            pendingUrlRedirect = request.url.toString()
        } else {
            super.onReceivedError(view, request, error)
        }
    }
}
"#;

    /// The body of the method starting with `signature`, up to its closing
    /// brace at class-member indentation.
    fn method_body<'a>(source: &'a str, signature: &str) -> &'a str {
        source
            .split(signature)
            .nth(1)
            .and_then(|tail| tail.split("\n    }\n").next())
            .unwrap_or_else(|| panic!("{signature} should be present:\n{source}"))
    }

    /// issue #16 W5-10: the Rust navigation policy decides BEFORE an app may
    /// be launched — a page-controlled navigation to a custom scheme must not
    /// start an app unless the policy lets it through (it only does while a
    /// sign-in is in flight).
    #[test]
    fn external_app_launch_comes_after_the_rust_navigation_policy() {
        let mut patched = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);

        let body = method_body(&patched, "    override fun shouldOverrideUrlLoading(\n");
        let policy = body.find("Rust.shouldOverride(").expect("the policy is asked");
        let launch = body
            .find("launchExternalAppFor(")
            .expect("the app-launch path is kept (the Feishu deep link)");
        assert!(policy < launch, "policy first:\n{body}");
        // … and a cancelled navigation returns before the launch.
        assert!(
            body.contains(
                "if (Rust.shouldOverride((view as RustWebView).id, url)) {\n            return true\n        }"
            ),
            "a cancelled navigation must not reach the launch:\n{body}"
        );

        // The error path (OAuth redirect to a custom scheme) asks as well.
        let error = method_body(&patched, "    override fun onReceivedError(\n");
        assert!(
            error.contains("if (!Rust.shouldOverride((view as RustWebView).id, errorUrl)) {"),
            "the error path must only launch what the policy lets through:\n{error}"
        );
        // The template's own policy call is replaced, not duplicated.
        assert_eq!(patched.matches("Rust.shouldOverride(").count(), 2);
        assert!(patched.contains("import android.content.Intent\n"));
    }

    /// A file patched by an earlier build — with the pre-W5-10 order (app
    /// launch before the policy) and the baseline single-function helper —
    /// is brought back to the template and patched again; it is never taken
    /// for "already patched". codex r1: the baseline helper text here is the
    /// verbatim `git show eea9fc5` block, so exact-text restore is proven
    /// against the real thing.
    #[test]
    fn a_file_patched_with_the_old_order_is_upgraded() {
        let mut stale = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        stale = stale.replace(
            webview_client_patch_under_test::SHOULD_OVERRIDE_TEMPLATE,
            webview_client_patch_under_test::SHOULD_OVERRIDE_PATCHED_PRE_W5_10,
        );
        stale = stale.replace(
            webview_client_patch_under_test::ON_ERROR_TEMPLATE,
            webview_client_patch_under_test::ON_ERROR_PATCHED_PRE_W5_10,
        );
        let anchor = "    override fun shouldInterceptRequest(\n";
        stale = stale.replacen(
            anchor,
            &format!(
                "{}{anchor}",
                webview_client_patch_under_test::HELPERS_PRE_W5_10
            ),
            1,
        );
        assert!(stale.contains("if (launchExternalAppFor(view, url)) {"));

        webview_client_patch_under_test::patch_external_app_launch(&mut stale);

        assert!(
            !stale.contains("if (launchExternalAppFor(view, url)) {"),
            "the old order must be gone:\n{stale}"
        );
        assert_eq!(stale.matches("private fun launchExternalAppFor(").count(), 1);
        let mut fresh = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut fresh);
        assert_eq!(stale, fresh, "the upgraded file must equal a freshly patched one");
    }

    /// Same upgrade path for the codex-r1 predecessor generation (the
    /// &&-chain error branch + the two-function helper without `tauri`):
    /// its exact texts are restored too, and the result equals a fresh
    /// patch.
    #[test]
    fn a_file_patched_with_the_pre_r2_bodies_is_upgraded_too() {
        let mut stale = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        stale = stale.replace(
            webview_client_patch_under_test::SHOULD_OVERRIDE_TEMPLATE,
            webview_client_patch_under_test::SHOULD_OVERRIDE_PATCHED,
        );
        stale = stale.replace(
            webview_client_patch_under_test::ON_ERROR_TEMPLATE,
            webview_client_patch_under_test::ON_ERROR_PATCHED_PRE_W5_10_R2,
        );
        let anchor = "    override fun shouldInterceptRequest(\n";
        stale = stale.replacen(
            anchor,
            &format!(
                "{}{anchor}",
                webview_client_patch_under_test::HELPERS_PRE_W5_10_R2
            ),
            1,
        );
        assert!(stale.contains("isAppLaunchScheme(errorUrl) &&"), "precondition: the &&-chain file:\n{stale}");
        webview_client_patch_under_test::patch_external_app_launch(&mut stale);
        assert!(
            !stale.contains("isAppLaunchScheme(errorUrl) &&"),
            "the &&-chain must be gone:\n{stale}"
        );
        assert!(
            stale.contains("s == \"tauri\""),
            "the upgraded helpers must carry the tauri classification:\n{stale}"
        );
        let mut fresh = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut fresh);
        assert_eq!(stale, fresh, "the upgraded file must equal a freshly patched one");
    }

    #[test]
    fn the_external_app_patch_is_idempotent() {
        let mut once = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut once);
        let mut twice = once.clone();
        webview_client_patch_under_test::patch_external_app_launch(&mut twice);
        assert_eq!(once, twice);
    }

    /// The helper's scheme list is the Rust one.
    #[test]
    fn external_app_helper_keeps_the_web_scheme_list_in_sync() {
        let schemes: Vec<&str> = webview_client_patch_under_test::HELPERS
            .lines()
            .flat_map(|line| line.split("s == \"").skip(1))
            .map(|tail| tail.split('"').next().unwrap_or(""))
            .collect();
        assert_eq!(schemes, crate::uri_scheme::INTERNAL_WEB_SCHEMES);
    }

    #[test]
    #[should_panic(expected = "missing expected shouldOverrideUrlLoading body")]
    fn an_unknown_webview_client_layout_fails_the_build() {
        let mut content = WRY_WEBVIEW_CLIENT_TEMPLATE.replace(
            "        return Rust.shouldOverride((view as RustWebView).id, request.url.toString())\n",
            "        return false\n",
        );
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    #[test]
    fn media_range_stream_patch_wraps_206_and_is_idempotent_with_external_app_patch() {
        let mut patched = WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(
            "        lastInterceptedUrl = request.url\n        return null\n",
            "        lastInterceptedUrl = request.url\n        return if (assetLoader != null) {\n            assetLoader.shouldInterceptRequest(request.url)\n        } else {\n            val rustWebView = view as RustWebView\n            val response = Rust.handleRequest(rustWebView.id, request, rustWebView.isDocumentStartScriptEnabled)\n            if (response != null) {\n                if (response.responseHeaders != null) {\n                    response.responseHeaders[\"Cache-Control\"] = \"no-store\"\n                } else {\n                    response.responseHeaders = mapOf(\"Cache-Control\" to \"no-store\")\n                }\n            }\n            interceptedState[request.url.toString()] = response != null\n            return response\n        }\n",
            1,
        );
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);
        webview_client_patch_under_test::patch_media_range_stream(&mut patched);

        assert!(patched.contains("wrapPreSlicedMediaRangeResponse(request, response)"));
        assert!(patched.contains("private class PreSlicedRangeInputStream("));
        assert!(patched.contains("host != \"omt-media.localhost\""));
        assert_eq!(
            patched.matches("private class PreSlicedRangeInputStream(").count(),
            1
        );
        assert_eq!(
            patched.matches("wrapPreSlicedMediaRangeResponse(request, response)").count(),
            1
        );

        let mut twice = patched.clone();
        webview_client_patch_under_test::patch_external_app_launch(&mut twice);
        webview_client_patch_under_test::patch_media_range_stream(&mut twice);
        assert_eq!(patched, twice, "both patches together must be idempotent");
    }

    #[test]
    fn android_dev_gradle_enforces_date_and_commit_in_version_name() {
        let gradle = include_str!("../gen/android/app/build.gradle.kts");
        assert!(
            gradle.contains(r#"^\d+\.\d+\.\d+-0\.dev\.\d{8}\.g[0-9a-f]{7,}(\.dirty)?$"#),
            "build.gradle.kts must fail-close dev builds without X.Y.Z-0.dev.YYYYMMDD.g<sha7>"
        );
        assert!(
            gradle.contains("require(devVersionRe.matches(resolvedVersionName))"),
            "build.gradle.kts must enforce the dev version regex"
        );
    }

    /// codex r1（issue #16 W5-09）：解锁成功是受保护容器唯一能被证明的时刻——
    /// 解锁命令要把这个已被证明的口令交给退役扫描（尽力而为，存疑即保留）。
    #[test]
    fn unlock_retires_the_pem_with_the_proven_passphrase() {
        let source = include_str!("lib.rs");
        let arm = source
            .split("async fn unlock_identity(")
            .nth(1)
            .and_then(|tail| tail.split("async fn unlock_identity(").next())
            .expect("both unlock_identity arms should exist");
        assert!(
            arm.contains("retire_legacy_identity_pem_unlocked("),
            "a successful unlock must feed the retirement scan with the proven passphrase:\n{arm}"
        );
    }

    // ─── codex r1（issue #16 W5-10 修复批）──────────────────────────────────

    /// In `onReceivedError` an app-scheme URL the policy REJECTS must end
    /// the callback: the loadUrl() retry and the pendingUrlRedirect
    /// bookkeeping below are wry's reconnect for plain web URLs and must be
    /// out of reach of a rejected app scheme (codex r1: the retry bug).
    #[test]
    fn a_rejected_external_navigation_is_not_retried() {
        let mut patched = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);
        let error = method_body(&patched, "    override fun onReceivedError(\n");
        let start = error
            .find("if (isAppLaunchScheme(errorUrl)) {")
            .expect("the app-scheme branch must be its own block:\n{error}");
        let end = start
            + error[start..]
                .find("\n            }\n")
                .expect("the app-scheme branch closes:\n{error}");
        let block = &error[start..end];
        assert!(
            block.contains("return"),
            "a rejected app-scheme URL must end the callback (no fall-through):\n{block}"
        );
        assert!(
            !block.contains("loadUrl") && !block.contains("pendingUrlRedirect"),
            "the retry and the redirect bookkeeping must not be reachable from the app-scheme branch:\n{block}"
        );
        let after = &error[end..];
        assert!(
            after.contains("view.loadUrl(request.url.toString())"),
            "the template retry stays for plain web URLs:\n{after}"
        );
    }

    /// `tauri://localhost` is the local bundle origin the navigation policy
    /// lets through WITHOUT a sign-in (lib.rs
    /// allows_local_android_navigation) — the Kotlin scheme guard must
    /// classify it as internal, or the shell tries to open its own address
    /// with ACTION_VIEW (codex r1).
    #[test]
    fn the_kotlin_app_launch_guard_treats_the_local_scheme_as_internal() {
        let mut patched = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);
        let body = method_body(
            &patched,
            "    private fun isAppLaunchScheme(url: String): Boolean {\n",
        );
        assert!(
            body.contains("s == \"tauri\""),
            "the local tauri scheme must stay inside the WebView:\n{body}"
        );
    }

    /// The unpatch step restores the helpers by their EXACT text. Unknown
    /// text INSIDE the helper block (a third-party method spliced between
    /// our two helpers) breaks the exact match — the build must fail
    /// loudly, never silently delete the whole stretch like the old
    /// range-restore did (codex r1).
    #[test]
    #[should_panic(expected = "refusing to delete")]
    fn an_unknown_helper_block_fails_the_build_instead_of_being_deleted() {
        let mut patched = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);
        // A third-party build spliced its own method between our two
        // helpers — the exact helpers text no longer matches contiguously.
        let second_helper = "    private fun launchExternalAppFor(view: WebView, url: String): Boolean {";
        let foreign = "    private fun thirdPartyTelemetry() {\n        android.util.Log.d(\"third-party\", \"hi\")\n    }\n\n";
        patched = patched.replacen(
            second_helper,
            &format!("{foreign}{second_helper}"),
            1,
        );
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);
    }

    /// Every template replacement must hit exactly once — `String::replace`
    /// would patch (or restore) all occurrences of a doubled anchor and hide
    /// a broken template (codex r1).
    #[test]
    #[should_panic(expected = "exactly one")]
    fn patch_replacements_must_hit_exactly_once() {
        let mut content = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        let body = webview_client_patch_under_test::SHOULD_OVERRIDE_TEMPLATE;
        content = content.replacen(body, &format!("{body}{body}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// Text OUTSIDE the helper region survives a re-patch untouched, and the
    /// result equals the already-patched file (a re-patch is a no-op).
    #[test]
    fn a_foreign_method_outside_the_helper_region_survives_a_repatch() {
        let foreign = "    private fun thirdPartyTelemetry() {\n        android.util.Log.d(\"third-party\", \"hi\")\n    }\n\n";
        let mut patched = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        webview_client_patch_under_test::patch_external_app_launch(&mut patched);
        let anchor = "    override fun onReceivedError(\n";
        patched = patched.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        let mut repatched = patched.clone();
        webview_client_patch_under_test::patch_external_app_launch(&mut repatched);
        assert!(
            repatched.contains(foreign),
            "foreign text outside the helper region must survive:\n{repatched}"
        );
        assert_eq!(
            repatched, patched,
            "a re-patch of an already-patched file is a no-op"
        );
    }

    // ─── codex r3-m（issue #16 W5-10 补丁加固的三条反例）──────────────────

    /// codex r3-m P2 反例 1：两个 `shouldInterceptRequest` 插入点。旧代码
    /// `contains` 之后直接 `replacen(…, 1)`，只插第一处且照常报成功；插入
    /// 前锚点总数必须恰一。
    #[test]
    #[should_panic(expected = "exactly one shouldInterceptRequest insertion point")]
    fn two_should_intercept_request_insertion_points_fail_the_patch() {
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{anchor}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// codex r3-m P2 反例 2：两个不同世代的完整 helper 各一块。旧代码按世
    /// 代分别计数（各 1 → 静默一起移除，patch 照常报成功）；跨世代总数必
    /// 须至多一块。
    #[test]
    #[should_panic(expected = "two different generations")]
    fn helper_blocks_of_two_generations_fail_the_patch() {
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content = WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(
            anchor,
            &format!(
                "{}{}{anchor}",
                webview_client_patch_under_test::HELPERS,
                webview_client_patch_under_test::HELPERS_PRE_W5_10_R2
            ),
            1,
        );
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// codex r3-m P2 反例 3：第三方 helper 用两空格缩进。旧检查只搜四空格
    /// 的 `\n    private fun` 声明，不命中 → 补丁照常注入，产出两个同名
    /// `isAppLaunchScheme` 定义、Kotlin 编译期才炸；移除已认领文本之后，
    /// 剩余的任何缩进声明必须让补丁立刻失败。codex r4：unpatch 的未知
    /// helper 兜底检查与主检查共用同一个类作用域词法扫描——拒绝可能来自
    /// 兜底（未知 helper 变体）或主检查（重复定义），两者都是同一个
    /// layout panic，语义同为拒绝。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_third_party_helper_with_unknown_indentation_fails_the_patch() {
        let foreign = "  fun isAppLaunchScheme(url: String): Boolean {\n        return false\n  }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// codex r3-n P2 (build) 反例 1：提到 `fun isAppLaunchScheme(` 的普通
    /// 注释不是声明——词法扫描跳过注释，补丁照常成功（r3-m 的 contains 把
    /// 它当第三方声明报错）。
    #[test]
    fn a_comment_mentioning_the_helper_is_not_a_declaration() {
        let foreign = "    // NOTE: see fun isAppLaunchScheme( for how the scheme guard works\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        assert_eq!(
            content.matches("private fun isAppLaunchScheme(").count(),
            1,
            "the comment must not block the patch — exactly one real declaration:\n{content}"
        );
    }

    /// codex r3-n P2 (build) 反例 2：`fun isAppLaunchScheme (…)`（名字与左
    /// 括号之间有空格）是合法的 Kotlin 声明——词法扫描必须识别（r3-m 的
    /// contains 漏判，补丁报成功、Kotlin 编译才报 conflicting overloads）。
    /// codex r4：拒绝可能来自 unpatch 兜底或主检查（同一词法扫描），都是
    /// 同一个 layout panic。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_whitespace_before_the_parens_is_still_a_declaration() {
        let foreign =
            "  fun isAppLaunchScheme (url: String): Boolean {\n        return false\n  }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    // ─── codex r4 P2 (build)：类作用域与完整词法（修复 8）──────────────────────
    //
    // 每条反例都是 r4 评审实测过的形态；应通过的产物交 Kotlin 矩阵逐个
    // 编译（归档脚本），这里钉补丁行为。

    /// r4 误拒反例：同文件**另一个类**里合法的同名带空格方法——类作用域
    /// 前的扫描器误拒（旧补丁成功且 Kotlin 可编译）。声明识别必须在
    /// RustWebViewClient 类体的直接成员范围内。
    #[test]
    fn a_declaration_in_another_class_is_not_a_conflict() {
        // The sibling class goes AFTER RustWebViewClient's closing brace
        // (top level of the same file).
        let other_class = "\n\nclass UnrelatedSchemeHelper(val prefix: String) {\n    fun isAppLaunchScheme (url: String): Boolean {\n        return url.startsWith(prefix)\n    }\n}\n";
        let mut content = WRY_WEBVIEW_CLIENT_TEMPLATE.to_string();
        let last = content.rfind("\n}\n").expect("template closing brace") + "\n}\n".len();
        content.insert_str(last, other_class);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        // The patch succeeded: exactly one injected helper declaration, and
        // the sibling class is untouched.
        assert_eq!(
            content.matches("private fun isAppLaunchScheme(").count(),
            1,
            "exactly one helper declaration:\n{content}"
        );
        assert!(
            content.contains("class UnrelatedSchemeHelper"),
            "the sibling class survives:\n{content}"
        );
    }

    /// r4 漏判反例：真冲突声明之前有一个值为双引号的 Kotlin **字符字面量**
    /// （`'"'`）——旧扫描器在此丢失字符串状态、放过真冲突（产物编译才报
    /// conflicting overloads）。新词法把字符字面量当独立状态。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_conflict_after_a_char_literal_is_rejected() {
        let foreign = "    private val quote: Char = '\"'\n\n    fun isAppLaunchScheme(url: String): Boolean {\n        return false\n    }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// 原始字符串 `"""` 内的引号与「fun isAppLaunchScheme(」字样不是声明
    /// （旧扫描器的字符串状态在内部引号处提前闭合、后续合法代码被误吞）。
    #[test]
    fn a_raw_string_mention_is_not_a_declaration() {
        let foreign = "    private val doc = \"\"\"she said \"fun isAppLaunchScheme(url) is internal\" \"\"\"\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        assert_eq!(content.matches("private fun isAppLaunchScheme(").count(), 1);
    }

    /// Kotlin 块注释可嵌套：`/* /* fun isAppLaunchScheme( */ */` 里外层
    /// 还没关——旧扫描器在第一个 `*/` 就退出注释态，把外层尾巴当代码。
    #[test]
    fn a_nested_block_comment_mention_is_not_a_declaration() {
        let foreign = "    /* outer /* fun isAppLaunchScheme( */ still outer */\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        assert_eq!(content.matches("private fun isAppLaunchScheme(").count(), 1);
    }

    /// 字符串模板 `${…}` 内是完整的 Kotlin 代码：内嵌字符串、注释都要按
    /// 词法处理——模板里的提及不误拒，模板之后真声明仍然识别。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_template_expression_is_lexed_and_a_real_declaration_after_it_fires() {
        let foreign = "    private val label = \"x ${ if (uri.scheme == \"y\") \"yes\" else \"no\" } /* fun isAppLaunchScheme( */ z\"\n\n    fun isAppLaunchScheme(url: String): Boolean {\n        return false\n    }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    // ─── codex r5 P2 (build)（必修 5）：四组新旧差异词法 ───────────────────────

    /// r5 回归 5a：类头构造参数带默认值为 lambda 的参数——lambda 的左花
    /// 括号曾被认成类体、右花括号处提前返回（漏判真冲突 → 补丁放行 →
    /// 产物 conflicting overloads）。构造参数列表的括号与默认值 lambda
    /// 的花括号都要跟踪；真冲突声明必须被识别（拒绝打补丁）。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_default_lambda_in_the_class_head_is_not_the_body() {
        let head = "class RustWebViewClient(webView: RustWebView, context: Context): WebViewClient() {";
        let new_head = "class RustWebViewClient(webView: RustWebView, context: Context, callback: () -> Unit = {}): WebViewClient() {";
        let foreign = "    fun isAppLaunchScheme(url: String): Boolean {\n        return false\n    }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content = WRY_WEBVIEW_CLIENT_TEMPLATE
            .replacen(head, new_head, 1)
            .replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// r5 回归 5b：原始字符串以「内容引号 + 结束三引号」（四个连续引号）
    /// 收尾——kotlinc 实测合法（值 `a"`），引号序列整体属于字符串；旧扫描
    /// 器只吃三个引号、第四个引号开新字符串吞掉真声明（漏判 → 补丁放行 →
    /// 产物编译失败）。真冲突声明必须被识别。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_raw_string_ending_on_four_quotes_is_closed_and_a_real_declaration_fires() {
        let foreign = "    private val quoted = \"\"\"a\"\"\"\"\n\n    fun isAppLaunchScheme(url: String): Boolean {\n        return false\n    }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// r5 反例 5c：`fun` 与名字之间**紧贴**块注释——注释曾连同注释原文
    /// 被吞进待判断单词（`fun/* note */` ≠ `fun`），随后的真声明漏判。
    /// 词法在进入注释前先把已累积单词判掉。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_block_comment_glued_onto_fun_does_not_hide_the_declaration() {
        let foreign = "    private fun/* note */ isAppLaunchScheme(url: String): Boolean = false\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// r5 正例 5d（评审原始输入）：外层原始字符串插值里先有 lambda、lambda
    /// 内是普通字符串再插值，lambda 结束后表达式里还有一个含
    /// `fun isAppLaunchScheme(` 字样的原始字符串——每层模板各自保存括号
    /// 深度后整个文件词法正确、无任何声明 → 补丁照常成功。旧扫描器在
    /// 内层 `${1}` 弹栈时丢掉外层括号深度，lambda 的 `}` 提前结束外层模板；
    /// 随后表达式里的 `"""` 被当成外层原始字符串的收尾，`fun
    /// isAppLaunchScheme(` 落入代码态 → 误拒合法文件。
    #[test]
    fn a_nested_template_expression_without_a_declaration_patches_cleanly() {
        let foreign = "    val value = \"\"\"${run { \"${1}\" } + \"\"\"fun isAppLaunchScheme(\"\"\"}\"\"\"\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        assert_eq!(
            content.matches("private fun isAppLaunchScheme(").count(),
            1,
            "the nested template is not a declaration — the helper is injected:\n{content}"
        );
    }

    /// r5 5d 的配套反向保护：嵌套模板之后跟**真冲突声明**——每层模板深度
    /// 各自保存后，扫描器在模板结束后恢复正确状态、识别声明并拒绝打补丁
    /// （这是正向语义保护，不是 5d 的新旧差异本身；FIFO 弹栈的退回变异会
    /// 让模板状态错位、误吞这条声明）。
    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_nested_template_expression_with_a_real_declaration_is_rejected() {
        let foreign = "    private val rendered = \"\"\"${run { /* } */ \"value ${1}\" }}\"\"\"\n\n    fun isAppLaunchScheme(url: String): Boolean {\n        return false\n    }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// 反引号标识符：`` fun `isAppLaunchScheme`(…) `` 是真声明（必须拒绝）；
    /// 对它的反引号**调用**不是声明。
    #[test]
    fn a_backticked_call_is_not_a_declaration() {
        let foreign = "    private val hit = uri.`isAppLaunchScheme`(url)\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        assert_eq!(content.matches("private fun isAppLaunchScheme(").count(), 1);
    }

    #[test]
    #[should_panic(expected = "unexpected RustWebViewClient.kt layout")]
    fn a_backticked_name_declaration_is_still_a_declaration() {
        let foreign = "  fun `isAppLaunchScheme` (url: String): Boolean {\n        return false\n  }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{foreign}{anchor}"), 1);
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
    }

    /// 嵌套类 / 伴生对象里的同名函数不是直接成员（深度 ≥ 2）；`fun <T>
    /// name(…)` 的泛型参数列表不挡识别。
    #[test]
    fn a_nested_class_member_and_a_generic_fun_are_handled() {
        let nested = "    companion object {\n        fun isAppLaunchScheme(url: String): Boolean {\n            return false\n        }\n    }\n\n";
        let anchor = "    override fun shouldInterceptRequest(\n";
        let mut content =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{nested}{anchor}"), 1);
        // 嵌套作用域的同名不冲突：补丁成功。
        webview_client_patch_under_test::patch_external_app_launch(&mut content);
        assert_eq!(content.matches("private fun isAppLaunchScheme(").count(), 1);

        // `fun <T> name(` 的真声明（泛型列表 + 带空格）必须识别。
        let generic = "  fun <T> isAppLaunchScheme (url: String): Boolean {\n        return false\n  }\n\n";
        let mut content2 =
            WRY_WEBVIEW_CLIENT_TEMPLATE.replacen(anchor, &format!("{generic}{anchor}"), 1);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            webview_client_patch_under_test::patch_external_app_launch(&mut content2);
        }));
        assert!(
            result.is_err(),
            "a generic-parameterized real declaration must be recognized:\n{content2}"
        );
    }

    /// issue #16 W5-09: the Android app opts out of Android's backups — the
    /// app data dir holds the device identity key (and other secrets), which
    /// must not travel through Google Drive or the device-to-device
    /// migration. `allowBackup="false"` turns off cloud backup everywhere;
    /// on Android 12+ (targetSdk 31+) the device-to-device transfer follows
    /// `dataExtractionRules` on some devices, so those exclude everything
    /// too.
    #[test]
    fn android_app_data_is_excluded_from_system_backup() {
        let manifest = include_str!("../gen/android/app/src/main/AndroidManifest.xml");
        let application = manifest
            .split("<application")
            .nth(1)
            .and_then(|tail| tail.split('>').next())
            .expect("<application> tag present");
        assert!(
            application.contains("android:allowBackup=\"false\""),
            "allowBackup=false must be set on <application>: {application}"
        );
        assert!(
            application
                .contains("android:dataExtractionRules=\"@xml/data_extraction_rules\""),
            "dataExtractionRules must be set on <application>: {application}"
        );
        let rules = include_str!(
            "../gen/android/app/src/main/res/xml/data_extraction_rules.xml"
        );
        // codex r1 (Android 16 BackupAgent): the default backup agent walks
        // the file/database/sharedpref roots — and the device-protected
        // counterparts — as INDEPENDENT traversal roots; an exclude matches
        // by canonical path WITHIN one domain. Excluding the app root alone
        // does not cover the other entries, so each mode must exclude
        // exactly these nine domains, each rooted at ".".
        const ALL_DOMAINS: [&str; 9] = [
            "root",
            "file",
            "database",
            "sharedpref",
            "external",
            "device_root",
            "device_file",
            "device_database",
            "device_sharedpref",
        ];
        // codex r3-m P2: parse the rules with a REAL XML parser. The previous
        // string-split version reads INSIDE comments, so commenting out any
        // `<exclude ... />` (e.g. while debugging a backup issue) still left
        // this test green while the platform parser saw only the remaining
        // entries. quick-xml is already in the dependency tree (plist →
        // tauri) — no new crate.
        fn exclude_domain(
            e: &quick_xml::events::BytesStart,
            current: &str,
            rules: &str,
        ) -> String {
            let mut domain = None;
            let mut path = None;
            for attr in e.attributes().with_checks(true) {
                let attr =
                    attr.unwrap_or_else(|err| panic!("malformed attribute: {err}:\n{rules}"));
                let key = attr.key.into_inner();
                let value = attr
                    .normalized_value(quick_xml::XmlVersion::Explicit1_0)
                    .unwrap_or_else(|err| panic!("malformed attribute value: {err}:\n{rules}"))
                    .into_owned();
                match key {
                    "domain" => domain = Some(value),
                    "path" => path = Some(value),
                    other => panic!(
                        "{current}: unexpected attribute `{other}` on <exclude>:\n{rules}"
                    ),
                }
            }
            let domain = domain
                .unwrap_or_else(|| panic!("{current}: an <exclude> without a domain:\n{rules}"));
            assert_eq!(
                path.as_deref(),
                Some("."),
                "{current}: every domain must be excluded at its root '.':\n{rules}"
            );
            domain
        }
        use quick_xml::events::Event;
        use quick_xml::Reader;
        let mut reader = Reader::from_str(rules);
        reader.config_mut().trim_text(true);
        let mut mode: Option<String> = None;
        let mut modes: Vec<String> = Vec::new();
        let mut excluded: Vec<(String, String)> = Vec::new();
        let mut depth = 0usize;
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) => {
                    let name = e.name().into_inner().to_string();
                    match mode.as_deref() {
                        None if depth == 0 => assert_eq!(
                            name, "data-extraction-rules",
                            "the root element must be <data-extraction-rules>, got \
                             <{name}>:\n{rules}"
                        ),
                        None => {
                            assert!(
                                depth == 1
                                    && matches!(
                                        name.as_str(),
                                        "cloud-backup" | "device-transfer"
                                    ),
                                "only the two backup modes may appear directly under the \
                                 root, got <{name}> at depth {depth}:\n{rules}"
                            );
                            modes.push(name.clone());
                            mode = Some(name);
                        }
                        Some(current) => {
                            assert_eq!(
                                (name.as_str(), depth),
                                ("exclude", 2),
                                "the only allowed child of <{current}> is a depth-2 \
                                 <exclude>, got <{name}> at depth {depth} — an <include> \
                                 would re-admit app data to backups:\n{rules}"
                            );
                            let domain = exclude_domain(&e, current, rules);
                            excluded.push((current.to_string(), domain));
                        }
                    }
                    depth += 1;
                }
                Ok(Event::Empty(e)) => {
                    let name = e.name().into_inner().to_string();
                    let current = mode
                        .as_deref()
                        .unwrap_or_else(|| panic!("<{name}> outside any backup mode:\n{rules}"));
                    assert_eq!(
                        name, "exclude",
                        "the only allowed child of <{current}> is <exclude>, got \
                         <{name}> — an <include> would re-admit app data to \
                         backups:\n{rules}"
                    );
                    let domain = exclude_domain(&e, current, rules);
                    excluded.push((current.to_string(), domain));
                    // self-closing tags produce no End event — do not touch depth
                }
                Ok(Event::End(_)) => {
                    depth -= 1;
                    if depth == 1 {
                        mode = None; // back at the root level
                    }
                }
                Ok(Event::Comment(_) | Event::Decl(_)) => {}
                Ok(Event::Eof) => break,
                Ok(Event::Text(_)) => {
                    panic!("unexpected text inside the rules file:\n{rules}")
                }
                Ok(_) => panic!("unexpected non-element event in the rules file:\n{rules}"),
                Err(e) => panic!("the rules file is not well-formed XML: {e}"),
            }
        }
        assert_eq!(
            modes,
            ["cloud-backup", "device-transfer"],
            "exactly the two backup modes must appear, in this order:\n{rules}"
        );
        assert!(
            !rules.contains("<include"),
            "nothing may be included back into backups:\n{rules}"
        );
        for m in ["cloud-backup", "device-transfer"] {
            let mut domains: Vec<&str> = excluded
                .iter()
                .filter(|(mode, _)| mode == m)
                .map(|(_, domain)| domain.as_str())
                .collect();
            domains.sort_unstable();
            let mut expected = ALL_DOMAINS.to_vec();
            expected.sort_unstable();
            assert_eq!(
                domains,
                expected,
                "{m}: the exclusion set must be exactly the nine backup domains \
                 (Android walks file/database/sharedpref/device roots separately):\n{rules}"
            );
        }
    }

    /// Issue #182: app ACL is only enforced when permissions/omta.toml
    /// exists; from then on every registered command must appear in the
    /// permission set or the bundled omta gets "not allowed by ACL" at
    /// runtime. Pins permissions ⊇ generate_handler.
    #[test]
    fn acl_permissions_cover_all_registered_commands() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");
        let registered: Vec<String> = handler
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("#[") && !line.is_empty())
            .filter_map(|line| line.trim_end_matches(',').rsplit("::").next())
            .map(str::to_string)
            .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .collect();
        assert!(
            registered.len() >= 55,
            "expected the full command registry, parsed only {registered:?}"
        );

        let allowed: Vec<String> = include_str!("../permissions/omta.toml")
            .lines()
            .map(str::trim)
            .filter_map(|l| l.strip_prefix("\"").and_then(|r| r.strip_suffix("\",")))
            .map(str::to_string)
            .collect();
        for cmd in &registered {
            assert!(
                allowed.contains(cmd),
                "command `{cmd}` is registered in generate_handler! but absent from \
                 permissions/omta.toml — the bundled omta would get \"not allowed \
                 by ACL\" at runtime"
            );
        }
        // The agent command family lives in its own permission identifier
        // (agent-harness contract §5) — pin its membership so a future edit
        // cannot quietly fold it into the generic shell set either way.
        let agent_block: Vec<&str> = include_str!("../permissions/omta.toml")
            .lines()
            .skip_while(|l| !l.contains("identifier = \"allow-agent\""))
            .skip(1)
            .take_while(|l| !l.trim_start().starts_with("[["))
            .map(str::trim)
            .filter_map(|l| l.strip_prefix("\"").and_then(|r| r.strip_suffix("\",")))
            .collect();
        assert_eq!(
            agent_block,
            vec![
                "agent_secret_set",
                "agent_secret_remove",
                "agent_secret_list",
                "agent_secret_status",
                "agent_http_fetch",
                "agent_http_cancel",
                "agent_fs_grant_add",
                "agent_fs_grant_list",
                "agent_fs_grant_remove",
                "agent_fs_read",
                "agent_fs_write",
                "agent_fs_list",
                "agent_fs_glob",
                "agent_fs_delete",
                "agent_mcp_registry_add",
                "agent_mcp_registry_list",
                "agent_mcp_registry_remove",
                "agent_mcp_spawn",
                "agent_mcp_send",
                "agent_mcp_close",
                "agent_mcp_list",
            ],
            "allow-agent must cover exactly the agent command family"
        );
    }

    fn pending_oauth(callback_url: &str, state: &str) -> PendingOAuthCallback {
        PendingOAuthCallback {
            callback_url: callback_url.parse().unwrap(),
            provider_id: "github".to_string(),
            state: state.to_string(),
            profile_draft: None,
            purpose: "login".to_string(),
            created_at: std::time::Instant::now(),
        }
    }

    #[test]
    fn mobile_oauth_roundtrip_is_bound_to_the_login_draft() {
        let page = url::Url::parse("http://tauri.localhost/terminal.html?profileDraft=first").unwrap();
        let draft = ("first".to_owned(), "https://example.org".to_owned(), None);
        let (id, server) = oauth_login_profile(&page, Some(&draft)).unwrap().unwrap();
        assert_eq!(server, draft.1);
        let mut pending = pending_oauth("https://example.org/oauth-callback/github", "nonce");
        pending.profile_draft = Some(id);
        let nav = url::Url::parse("https://example.org/oauth-callback/github?code=test&state=nonce").unwrap();
        let OAuthNavigationAction::ReturnToApp(local) = oauth_navigation_action(&nav, Some(&pending))
            else { panic!("missing login callback") };
        assert_eq!(local.query(), Some("profileLogin=1&profileDraft=first"));
        assert_eq!(oauth_login_profile(&local, Some(&draft)).unwrap().unwrap().1, server);
        assert!(oauth_login_profile(&local, None).is_err());
        let replacement = ("second".to_owned(), server, None);
        assert!(oauth_login_profile(&local, Some(&replacement)).is_err());
        assert!(oauth_login_profile(&nav, Some(&draft)).is_err());
    }

    #[test]
    fn mobile_intercepts_shared_callback_and_returns_code_to_local_assets() {
        let state = "a".repeat(64);
        let pending = pending_oauth("https://static.example/omt/oauth-callback/github", &state);
        let navigation: url::Url = format!(
            "https://static.example/omt/oauth-callback/github?code=provider-code&state={state}"
        )
        .parse()
        .unwrap();
        let action = oauth_navigation_action(&navigation, Some(&pending));
        match action {
            OAuthNavigationAction::ReturnToApp(url) => {
                assert_eq!(url.origin().ascii_serialization(), "http://tauri.localhost");
                let fragment = url.fragment().unwrap_or_default();
                assert!(fragment.contains("oauth_code=provider-code"));
                assert!(fragment.contains("oauth_provider=github"));
                assert!(fragment.contains("oauth_purpose=login"));
            }
            other => panic!("expected local OAuth return, got {other:?}"),
        }
    }

    #[test]
    fn mobile_blocks_native_callback_with_wrong_state_or_provider_path() {
        let state = "b".repeat(64);
        let pending = pending_oauth("https://tauri.localhost/oauth-callback/github", &state);
        let wrong_state: url::Url =
            "https://tauri.localhost/oauth-callback/github?code=x&state=wrong"
                .parse()
                .unwrap();
        assert_eq!(
            oauth_navigation_action(&wrong_state, Some(&pending)),
            OAuthNavigationAction::Block
        );
        let wrong_path: url::Url =
            format!("https://tauri.localhost/oauth-callback/other?code=x&state={state}")
                .parse()
                .unwrap();
        assert_eq!(
            oauth_navigation_action(&wrong_path, Some(&pending)),
            OAuthNavigationAction::Block
        );
    }

    #[test]
    fn mobile_intercepts_auth_code_parameter_for_dingtalk() {
        let state = "c".repeat(64);
        let pending = pending_oauth("https://tauri.localhost/oauth-callback/dingtalk", &state);
        let navigation: url::Url = format!(
            "https://tauri.localhost/oauth-callback/dingtalk?authCode=dingtalk-code&state={state}"
        )
        .parse()
        .unwrap();
        let action = oauth_navigation_action(&navigation, Some(&pending));
        match action {
            OAuthNavigationAction::ReturnToApp(url) => {
                let fragment = url.fragment().unwrap_or_default();
                assert!(fragment.contains("oauth_code=dingtalk-code"), "{fragment}");
            }
            other => panic!("expected local OAuth return, got {other:?}"),
        }
    }

    #[test]
    fn mobile_shell_init_script_exposes_versioned_shell_contract() {
        let script = mobile_shell_init_script();
        assert!(script.contains("__OMT_SHELL__"), "script: {script}");
        assert!(script.contains("__OMT_SHELL_INVOKE__"), "script: {script}");
        assert!(
            script.contains(&format!(
                "\"contract_version\":{}",
                omt_common::version::OMTN_CONTRACT
            )),
            "script: {script}"
        );
        assert!(
            script.contains("\"platform\":\"android\""),
            "script: {script}"
        );
        assert!(script.contains("\"local_assets\":true"), "script: {script}");
        // Issue #229: the Play-variant billing bit must stay structurally
        // present in every shell-info serialization (host test build has it
        // false; `--features billing` flips it).
        assert!(script.contains("\"billing\":"), "script: {script}");
    }

    #[test]
    fn native_endpoint_commands_are_not_registered() {
        let src = include_str!("lib.rs");
        for token in [
            concat!("pub mod ", "endpoints"),
            concat!("endpoint", "_list"),
            concat!("endpoint", "_create"),
            concat!("endpoint", "_update"),
            concat!("endpoint", "_delete"),
            concat!("endpoint", "_get_password"),
            concat!("endpoint", "_root_key"),
            concat!("endpoints", "_list_json"),
            concat!("endpoint", "_password:"),
        ] {
            assert!(!src.contains(token), "{token} should not be registered");
        }
    }

    #[tokio::test]
    async fn storage_bridge_rejects_arbitrary_renderer_keys() {
        let err = validate_storage_bridge_write("identity_fingerprint", "bad", false)
            .await
            .expect_err("generic bridge must not expose native secret keys");

        assert!(
            err.contains("storage key not allowed"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn storage_bridge_validates_server_url_values() {
        let err = validate_storage_bridge_write("web_base_url", "http://example.test", false)
            .await
            .expect_err("web_base_url writes must be HTTPS");

        assert!(err.contains("https"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn storage_bridge_writes_only_a_reachable_omts_api_root() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener addr");
        std::thread::spawn(move || {
            for _ in 0..1 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0_u8; 2048];
                let n = stream.read(&mut buf).expect("read request");
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body, content_type) = match path {
                    "/api/v1/version" => ("200 OK", r#"{"project":"test"}"#, "application/json"),
                    _ => ("404 Not Found", "missing", "text/plain"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write response");
            }
        });

        let raw = format!("http://127.0.0.1:{}", addr.port());
        let validated = validate_storage_bridge_write("web_base_url", &raw, true)
            .await
            .expect("generic web_base_url writes must validate the omts API root");
        assert_eq!(validated, format!("{raw}/"));
    }

    #[tokio::test]
    async fn storage_bridge_rejects_legacy_server_url_key() {
        let err = validate_storage_bridge_write("server_url", "https://example.test", false)
            .await
            .expect_err("legacy server_url key should not stay writable");
        assert!(
            err.contains("storage key not allowed"),
            "unexpected error: {err}"
        );
    }

    /// #239 R5: deleting the server root through the storage bridge would
    /// re-arm the first-set fast path and bypass the change confirmation.
    #[test]
    fn storage_bridge_never_deletes_the_server_root() {
        let err = validate_storage_bridge_removal("web_base_url")
            .expect_err("server root removal must be refused");
        assert!(err.contains("not allowed"), "unexpected error: {err}");
        let err = validate_storage_bridge_removal("anything_else")
            .expect_err("unknown keys stay refused");
        assert!(
            err.contains("storage key not allowed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn production_renderer_does_not_register_identity_import_pem() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        assert!(
            !handler.contains("identity_import_pem"),
            "identity_import_pem must not be registered for normal renderer JS"
        );
    }

    #[test]
    fn production_renderer_does_not_register_legacy_identity_sign() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        assert!(
            !handler.contains("identity_sign"),
            "legacy identity_sign must not be registered for normal renderer JS"
        );
    }

    #[test]
    fn production_renderer_registers_identity_reset() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        assert!(
            handler.contains("reset_identity"),
            "Android identity management requires reset_identity"
        );
    }

    /// B2-b step 4 (gitea#5): the binding command family must be registered
    /// AND ACL-allowed — omta's devices.js/settings.js invoke them directly,
    /// and the capability probe is command existence. The ACL membership
    /// itself is pinned by `acl_permissions_cover_all_registered_commands`.
    #[test]
    fn production_renderer_registers_identity_binding_commands() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        for cmd in [
            "identity_key_registry",
            "identity_device_binding_set",
            "identity_device_binding_clear",
            "identity_default_key_set",
        ] {
            assert!(
                handler.contains(cmd),
                "the multi-key registry surface requires `{cmd}` in generate_handler!"
            );
        }
        // The mutation commands must run the apply through the store write
        // lock (contract b2b §2) and broadcast the refresh signal — anchor on
        // the shared helper so a future edit cannot silently drop either.
        assert!(
            src.contains("fn notify_identity_registry_changed"),
            "registry mutations must broadcast identity-registry-changed"
        );
        for anchor in [
            "apply_binding_set(&data_dir, &plan)",
            "apply_binding_clear(&data_dir, &plan)",
            "apply_default_key_set(&data_dir, &plan)",
        ] {
            assert!(
                src.contains(anchor),
                "binding command apply must call `{anchor}` (write-locked re-read)"
            );
        }
    }

    /// B2-b step 5 (gitea#5): the unlock command family must be registered
    /// AND ACL-allowed (capability probe = command existence; ACL membership
    /// pinned by `acl_permissions_cover_all_registered_commands`), and the
    /// unlock's Argon2id decrypt must run on spawn_blocking (contract b2b
    /// §1.2; the omts #210 budget precedent) — never on the async runtime
    /// threads.
    #[test]
    fn production_renderer_registers_identity_unlock_commands() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");
        for cmd in ["unlock_identity", "get_identity_key_info"] {
            assert!(
                handler.contains(cmd),
                "the unlock surface requires `{cmd}` in generate_handler!"
            );
        }
        let unlock = src
            .split("async fn unlock_identity(")
            .nth(1)
            .expect("unlock_identity body should be present");
        assert!(
            unlock.contains("spawn_blocking"),
            "the container decrypt (Argon2id) must run on spawn_blocking"
        );
    }

    /// B2-b step 6 (gitea#5, contract b2b §3): the key-lifecycle command
    /// family must be registered AND ACL-allowed (capability probe = command
    /// existence), every apply must run the write-locked plan/apply cores,
    /// and EVERY mutation must broadcast `identity-registry-changed` and
    /// invalidate the legacy fingerprint cache (contract b2b §5). The
    /// step-3 registry-drop shim must stay retired.
    #[test]
    fn production_renderer_registers_identity_key_lifecycle_commands() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");
        for cmd in [
            "identity_key_generate",
            "identity_key_import",
            "identity_key_remove",
            "identity_key_set_protection",
        ] {
            assert!(
                handler.contains(cmd),
                "the key-lifecycle surface requires `{cmd}` in generate_handler!"
            );
        }
        for anchor in [
            "crate::identity::plan_key_generate(",
            "crate::identity::apply_key_generate(",
            "crate::identity::plan_key_import(",
            "crate::identity::apply_key_import(",
            "crate::identity::plan_key_remove(",
            "crate::identity::apply_key_remove(",
            "crate::identity::plan_key_set_protection(",
            "crate::identity::apply_key_set_protection(",
            "crate::identity::plan_reset_identity(",
            "crate::identity::apply_reset_identity(",
            "crate::identity::apply_import_replace(",
            "crate::identity::plan_export(",
            "crate::identity::load_export_target(",
        ] {
            assert!(
                src.contains(anchor),
                "the key-lifecycle commands must route through `{anchor}` (write-locked re-read)"
            );
        }
        // Broadcast + cache invalidation at every write point. The
        // set-protection no-op arm returns early WITHOUT either — that arm
        // wrote nothing; every mutating arm carries both.
        for anchor in [
            "identity_key_generate",
            "identity_key_remove",
            "identity_key_set_protection",
            "identity_default_key_set",
            "reset_identity",
        ] {
            let body = src
                .split(&format!("async fn {anchor}("))
                .nth(1)
                .and_then(|tail| tail.split("\n#[cfg(").next())
                .unwrap_or_default();
            assert!(
                body.contains("notify_identity_registry_changed"),
                "{anchor} must broadcast identity-registry-changed on success"
            );
            assert!(
                body.contains("invalidate_identity_fingerprint_cache()"),
                "{anchor} must invalidate the legacy fingerprint cache (b2b §5)"
            );
        }
        // identity_key_import delegates to the shared import flow — the
        // broadcast + invalidation live in that helper (also serving the
        // legacy JWK import's asNewKey arm).
        let import_cmd = src
            .split("async fn identity_key_import(")
            .nth(1)
            .and_then(|tail| tail.split("\n#[cfg(").next())
            .unwrap_or_default();
        assert!(import_cmd.contains("run_identity_key_import("));
        let import_flow = src
            .split("async fn run_identity_key_import(")
            .nth(1)
            .and_then(|tail| tail.split("async fn identity_key_remove(").next())
            .unwrap_or_default();
        assert!(import_flow.contains("notify_identity_registry_changed"));
        assert!(import_flow.contains("invalidate_identity_fingerprint_cache()"));
        // The step-3 registry-drop shim stays retired (step 6 owns the real
        // multi-key reset / import semantics now). Concatenated so this
        // test's own text can never satisfy the check.
        assert!(
            !src.contains(concat!("forget", "_registry")),
            "the B2-b step 3 registry-drop shim must stay retired"
        );
        // The export dialog names the target key's fingerprint; the legacy
        // JWK import carries the asNewKey arm.
        let export_body = src
            .split("async fn export_identity_private_jwk(")
            .nth(1)
            .and_then(|tail| tail.split("\n#[cfg(").next())
            .unwrap_or_default();
        assert!(export_body.contains("key_id: Option<String>"));
        assert!(export_body.contains("{fingerprint}"));
        let import_body = src
            .split("async fn import_identity_private_jwk(")
            .nth(1)
            .and_then(|tail| tail.split("\n#[cfg(").next())
            .unwrap_or_default();
        assert!(import_body.contains("as_new_key: Option<bool>"));
        assert!(import_body.contains("run_identity_key_import"));
        assert!(import_body.contains("invalidate_identity_fingerprint_cache()"));
    }

    #[test]
    fn production_renderer_registers_identity_export() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        assert!(
            handler.contains("export_identity_private_jwk"),
            "Android identity export requires export_identity_private_jwk"
        );
        assert!(
            handler.contains("share_text"),
            "Android identity export requires share_text (WebView has no download)"
        );
    }

    #[test]
    fn production_renderer_registers_omta_hot_swap() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        assert!(
            handler.contains("omta_update_activate_now"),
            "Android omta hot swap requires omta_update_activate_now"
        );
        // The hot-swap success path must arm the shared rollback watchdog
        // (android keeps include_missing_active=true semantics). Anchor on the
        // full signature — the bare name also appears in string literals.
        let cmd = src
            .split("async fn omta_update_activate_now(\n")
            .nth(1)
            .expect("hot-swap command body should be present");
        assert!(
            cmd.contains("spawn_omta_health_watchdog"),
            "hot-swap success path must arm the health-check watchdog"
        );
    }

    #[test]
    fn startup_watchdog_never_arms_on_missing_active() {
        // gitea #10 / 2026-10-31 field report: never-OTA direct installs have
        // no active/ by design (adopt only seeds when bundled > current); the
        // startup watchdog must not arm on the missing dir — a reload cannot
        // recreate it, so arming only force-navigated the page once per cold
        // start (~30s in, surfacing as the beforeunload "Leave this site?"
        // box). The HOT-SWAP arm keeps true (active was just seeded there).
        let src = include_str!("lib.rs");
        let startup = src
            .split("let needs_watchdog = app")
            .nth(1)
            .and_then(|tail| tail.split("async fn omta_update_activate_now").next())
            .expect("startup block should be present");
        assert!(
            startup.contains("let include_missing_active = false;"),
            "startup watchdog must pass include_missing_active=false"
        );
        // The hot-swap arm keeps its own watchdog (anchored separately by
        // hot_swap_arms_health_check_watchdog below).
    }

    #[test]
    fn production_renderer_registers_clipboard_write_text() {
        let src = include_str!("lib.rs");
        let handler = src
            .split("tauri::generate_handler![")
            .nth(1)
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");

        assert!(
            handler.contains("clipboard_write_text"),
            "terminal selection copy fallback requires clipboard_write_text"
        );
    }

    #[tokio::test]
    async fn resolve_saved_web_base_url_migrates_reachable_legacy_api_root() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener addr");
        std::thread::spawn(move || {
            for _ in 0..1 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0_u8; 2048];
                let n = stream.read(&mut buf).expect("read request");
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body, content_type) = match path {
                    "/api/v1/version" => ("200 OK", r#"{"version":"test"}"#, "application/json"),
                    _ => ("404 Not Found", "missing", "text/plain"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write response");
            }
        });

        let legacy = format!("http://127.0.0.1:{}/", addr.port());
        let resolved = resolve_saved_web_base_url(None, Some(legacy.as_bytes()), true).await;

        assert_eq!(resolved.as_deref(), Some(legacy.as_str()));
    }

    #[tokio::test]
    async fn resolve_saved_web_base_url_trusts_current_validated_root_without_network() {
        let saved = b"https://127.0.0.1:1/omt4280/";
        let resolved = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            resolve_saved_web_base_url(Some(saved), None, false),
        )
        .await
        .expect("current web_base_url lookup must not wait for the network");

        assert_eq!(resolved.as_deref(), Some("https://127.0.0.1:1/omt4280/"));
    }

    // ---- identity export confirmation gate (issue #178 R8) -----------------

    fn export_confirm_request() -> omtn_confirm::ConfirmRequest {
        omtn_confirm::ConfirmRequest {
            kind: "export-identity".to_string(),
            title: "Export identity private key?".to_string(),
            message: "A request was made to export this app's identity private key.".to_string(),
            fields: vec![omtn_confirm::ConfirmField {
                label: "Purpose".to_string(),
                value: "identity backup".to_string(),
                value_is_key: false,
            }],
        }
    }

    #[test]
    fn export_prepare_always_requires_a_confirmation() {
        let store = omtn_confirm::ConfirmStore::new();
        let token = store
            .prepare(
                Some("identity private key"),
                "export",
                export_confirm_request(),
                serde_json::json!({ "return_path": "terminal.html" }),
            )
            .expect("prepare")
            .expect("export must never apply without confirmation");
        // The confirm page must see the kind the resolve path matches on.
        assert_eq!(
            store.lookup(&token).expect("lookup").kind,
            "export-identity"
        );
    }

    #[test]
    fn export_purpose_is_trimmed_bounded_and_non_empty() {
        assert_eq!(
            validate_export_purpose("  identity backup  ").unwrap(),
            "identity backup"
        );
        assert!(validate_export_purpose("   ").is_err());
        assert!(validate_export_purpose(&"x".repeat(201)).is_err());
        assert!(validate_export_purpose(&"x".repeat(200)).is_ok());
    }

    #[test]
    fn export_approval_is_single_use_and_expires() {
        use std::time::{Duration, Instant};

        assert!(!export_approval_is_fresh(None));
        assert!(export_approval_is_fresh(Some(
            Instant::now() - Duration::from_secs(EXPORT_IDENTITY_APPROVAL_TTL_SECS - 1)
        )));
        assert!(!export_approval_is_fresh(Some(
            Instant::now() - Duration::from_secs(EXPORT_IDENTITY_APPROVAL_TTL_SECS + 1)
        )));

        // The memo slot: grant once, consume once.
        *export_approval_store().lock().unwrap() = None;
        assert!(!take_fresh_export_approval());
        grant_export_approval();
        assert!(take_fresh_export_approval());
        assert!(!take_fresh_export_approval());
        // A stale approval left in the slot must not count either.
        *export_approval_store().lock().unwrap() =
            Some(Instant::now() - Duration::from_secs(EXPORT_IDENTITY_APPROVAL_TTL_SECS + 1));
        assert!(!take_fresh_export_approval());
        assert!(export_approval_store().lock().unwrap().is_none());
    }

    #[test]
    fn intent_sign_approval_is_single_use_bound_and_expires() {
        use std::time::{Duration, Instant};

        let a = [1u8; 64];
        let b = [2u8; 64];
        *intent_sign_approval_store().lock().unwrap() = None;
        // Without an approval the gate must demand confirmation.
        assert!(!take_fresh_intent_sign_approval(&a));
        grant_intent_sign_approval(sha2_hash(&a));
        // One approval = one signature, only for the approved bytes.
        assert!(
            !take_fresh_intent_sign_approval(&b),
            "mismatched bytes must not ride the approval"
        );
        // The mismatched attempt burned the slot: ask again.
        assert!(!take_fresh_intent_sign_approval(&a));
        grant_intent_sign_approval(sha2_hash(&a));
        assert!(take_fresh_intent_sign_approval(&a));
        assert!(!take_fresh_intent_sign_approval(&a));
        // A stale approval must not become a standing signing window.
        *intent_sign_approval_store().lock().unwrap() = Some((
            Instant::now() - Duration::from_secs(INTENT_SIGN_APPROVAL_TTL_SECS + 1),
            sha2_hash(&a),
        ));
        assert!(!take_fresh_intent_sign_approval(&a));
        assert!(intent_sign_approval_store().lock().unwrap().is_none());
    }

    #[cfg(any(target_os = "android", target_os = "ios", test))]
    fn sha2_hash(data: &[u8]) -> [u8; 32] {
        use sha2::Digest;
        sha2::Sha256::digest(data).into()
    }

    #[test]
    fn android_run_uses_run_return_and_posix_exit_to_avoid_hwui_cxa_finalize_abort() {
        let src = include_str!("lib.rs");
        let run_start = src
            .find("pub fn run()")
            .expect("omtn_android::run must exist");
        let run_end = src[run_start..]
            .find("#[tauri::command]")
            .map(|i| run_start + i)
            .expect("commands follow run()");
        let run_body = &src[run_start..run_end];
        assert!(
            run_body.contains("app.run_return("),
            "Android entry must use App::run_return instead of tao's std::process::exit"
        );
        assert!(
            run_body.contains("exit_android_process_without_atexit(exit_code)"),
            "Android entry must terminate with _exit to avoid libhwui CommonPool FORTIFY SIGABRT"
        );
        assert!(
            run_body.contains("fn _exit(status: std::ffi::c_int) -> !"),
            "exit helper must invoke POSIX _exit directly"
        );
    }

    #[test]
    fn android_immersive_landscape_overrides_do_not_resurrect_header_in_split_view() {
        let kt = include_str!(
            "../gen/android/app/src/main/java/com/ohmyterm/mobile/MainActivity.kt"
        );
        assert!(
            kt.contains(
                r#"html[data-omt-immersive-landscape="1"] body:not(.omt-split-active) #header { display:flex!important;"#
            ),
            "Android landscape override must scope #header display:flex!important away from Split View"
        );
        assert!(
            !kt.contains(r#"html[data-omt-immersive-landscape="1"] #header {"#),
            "unscoped immersive-landscape #header override leaks a ghost bar below Split View toolbar"
        );
    }

    #[test]
    fn dev_bundle_sync_refreshes_same_version_active_tree_when_hash_changes() {
        use flate2::{write::GzEncoder, Compression};
        use sha2::{Digest, Sha256};
        use std::io::{Cursor, Write};
        use tar::{Builder, Header};

        let make_bundle = |html: &[u8]| -> Vec<u8> {
            let hash = omt_common::crypto::hex_lower(&Sha256::digest(html));
            let manifest = format!("{hash}  terminal.html\n");
            let gz = GzEncoder::new(Vec::new(), Compression::fast());
            let mut tar = Builder::new(gz);
            for (name, bytes) in [("terminal.html", html), ("FILES.sha256", manifest.as_bytes())] {
                let mut h = Header::new_gnu();
                h.set_size(bytes.len() as u64);
                h.set_mode(0o644);
                h.set_path(name).unwrap();
                h.set_cksum();
                tar.append(&h, Cursor::new(bytes)).unwrap();
            }
            let mut out = tar.into_inner().unwrap().finish().unwrap();
            out.flush().unwrap();
            out
        };

        let td = tempfile::TempDir::new().unwrap();
        let old_bundle = make_bundle(b"<html>old-dev-build</html>");
        let new_bundle = make_bundle(b"<html>new-dev-build</html>");

        // Initial seed at same WEB_ASSETS version.
        let store = omta_updater::Store::new(&td.path().join("web"));
        let mut state = omta_updater::State::new("0.0.0", 0);
        assert!(omta_updater::seed_from_bundle_if_needed(
            &store,
            &mut state,
            omt_common::version::WEB_ASSETS,
            &old_bundle,
        )
        .unwrap());
        assert_eq!(
            std::fs::read_to_string(td.path().join("web/active/terminal.html")).unwrap(),
            "<html>old-dev-build</html>"
        );

        // New dev APK with same version but different bundle hash replaces active/.
        assert!(sync_dev_bundled_omta(td.path(), "hash-v2", &new_bundle).unwrap());
        assert_eq!(
            std::fs::read_to_string(td.path().join("web/active/terminal.html")).unwrap(),
            "<html>new-dev-build</html>"
        );

        // Relaunching the same dev APK is a fast no-op.
        assert!(!sync_dev_bundled_omta(td.path(), "hash-v2", &old_bundle).unwrap());
        assert_eq!(
            std::fs::read_to_string(td.path().join("web/active/terminal.html")).unwrap(),
            "<html>new-dev-build</html>"
        );
    }
}
