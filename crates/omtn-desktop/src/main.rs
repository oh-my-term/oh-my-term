#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod page_session;
mod clipboard;
mod identity;
mod identity_registry;
mod local_device;
mod proxy_config;
mod save_file;
mod shell_config;
#[cfg(any(target_os = "macos", test))]
mod mac_window_state;
mod ssh_install;
mod ws_proxy;
#[path = "../../omtn_remote_debug.rs"]
mod omtn_remote_debug;
#[path = "../../omtn_direct.rs"]
mod omtn_direct;
#[path = "../../omtn_workspace.rs"]
mod omtn_workspace;

#[path = "../../omtn-installer.rs"]
mod installer;

#[path = "../../omtn_shell.rs"]
mod omtn_shell;
use omtn_shell::declares_omta_capability;

#[path = "../../omtn-confirm.rs"]
mod omtn_confirm;
#[path = "../../omtn-clipboard-access.rs"]
mod clipboard_access;
#[path = "../../omtn-confirm-dialog.rs"]
mod confirm_dialog;

#[path = "../../omtn_agent.rs"]
mod omtn_agent;
#[path = "../../omtn_p2p_host.rs"]
mod omtn_p2p_host;
#[path = "../../omtn_network_path.rs"]
mod omtn_network_path;

#[path = "../../omtn_theme.rs"]
mod omtn_theme;
#[path = "../../omtn_media_stream.rs"]
mod media_stream;

#[path = "../../omtn_page_session_core.rs"]
pub mod omtn_page_session_core;

#[path = "../../omtn_store_update.rs"]
mod omtn_store_update;

// 连接密钥默认 comment 的设备名兜底（hostname 分支）——与 omtn-android 同名挂载。
#[path = "../../omtn_device_name.rs"]
mod omtn_device_name;

// Multi-omts profile registry core (issue #18). Mounted the same way by the
// mobile shell; all file I/O and window binding live in this crate.
#[path = "../../omtn_profiles.rs"]
mod omtn_profiles;
// Peer transfer is shared with the mobile shell (gitea #19 Phase 3): the
// service, protocol plumbing and mDNS module live at the crates/ root and
// are mounted by both shells; platform differences are cfg-gated inside.
#[path = "../../omtn_peer.rs"]
mod peer;
#[path = "../../omtn_peer_discovery.rs"]
mod peer_discovery;

use identity::{
    get_identity_fingerprint, get_identity_key_info, get_identity_pubkey_ssh,
    identity_custom_key_clear, identity_custom_key_pick, identity_custom_key_set,
    identity_custom_key_status, identity_default_key_set, identity_device_binding_clear,
    identity_device_binding_set, identity_key_registry, identity_unlock_cancel, sign_with_identity,
    unlock_identity, IdentityState,
};
use omtn_profiles::{
    find_profile, LifecycleState, Profile, ProfileRegistry, StorageMode, DEFAULT_PROFILE_ID,
};
use omtn_shell::OmtaUpdateStatus;
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder},
    tray::TrayIconBuilder,
    Manager, WindowEvent,
};
use tauri_plugin_shell::ShellExt;

const BUILTIN_OMTA_PUBKEY_B64: Option<&str> = match option_env!("OMTA_RELEASE_PUBKEY_B64") {
    Some(value) => Some(value),
    None => option_env!("OMT_RELEASE_PUBKEY_B64"),
};

/// gitea#14: the zero-config omta update channel — the official GitHub
/// releases channel (the `latest/download` alias the release pipeline
/// publishes one signed manifest + bundle per WEB_ASSETS version into). The
/// manifest's `bundle.url` is relative, so this is a *transport* choice only:
/// trust still comes from the builtin release-key pin (validate_update_config's
/// `or(builtin)` fallback), which is unchanged. An explicitly stored
/// `omta_manifest_url` always wins, so pointing a shell at a self-hosted or
/// mirrored channel (the old `<server>/dist/omta-update.json` shape included)
/// stays a user decision made through the confirm gate, never a default.
const DEFAULT_OMTA_MANIFEST_URL: &str =
    "https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json";

/// Health-check deadline for a freshly activated omta (startup or hot swap):
/// if `omta_ready` does not commit within this window, the watchdog rolls
/// back to the previous version and reloads. Mirrors omtn-android's constant.
const OMTA_HEALTH_CHECK_DEADLINE_SECS: u64 = 30;

/// Reload each local omta window. The caller reloads after its activation IPC
/// reply, so exclude it on a successful swap and include it on rollback.
fn reload_omta_windows(app: &tauri::AppHandle, except: Option<&str>) {
    for (label, window) in app.webview_windows() {
        if Some(label.as_str()) == except {
            continue;
        }
        if !label.starts_with("oauth") && label != "sensitive-confirm"
            && window.url().is_ok_and(|url| {
                clipboard_access::local_shell_origin(&url)
                    && entry_allowed_for_window(&label, url.path().trim_start_matches('/'))
            })
        {
            let _ = window.reload();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum OAuthNavigationAction {
    Allow,
    Block,
    Callback {
        code: Option<String>,
        state: String,
        error: Option<String>,
        message: Option<String>,
    },
}

#[derive(Clone, serde::Serialize)]
struct OAuthCallbackPayload {
    code: Option<String>,
    state: String,
    error: Option<String>,
    message: Option<String>,
}

pub(crate) fn config_path() -> Option<std::path::PathBuf> {
    config_root_dir().map(|dir| dir.join("desktop.json"))
}

// ---------------------------------------------------------------------------
// Multi-profile state (issue #18)
// ---------------------------------------------------------------------------

/// `<config>/oh-my-term` — the directory that also holds `desktop.json`.
fn config_root_dir() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    let config = desktop_home().map(|home| home.join(".config"));
    #[cfg(not(test))]
    let config = dirs::config_dir();
    config.map(|d| d.join("oh-my-term"))
}

// Windows known folders ignore HOME. Tests must stay inside their temporary home.
fn desktop_home() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(home) = std::env::var_os("HOME") {
        return Some(home.into());
    }
    dirs::home_dir()
}

const TERMINAL_DEFAULT_SIZE: (f64, f64) = (1200.0, 800.0);
const TERMINAL_MIN_SIZE: (f64, f64) = (800.0, 600.0);

/// Remembered geometry for business (terminal) windows. The size is shared by
/// every profile: it describes the user's screen, not the server, so opening
/// another omts must not resize the window back to a stale per-profile value.
/// Switcher/confirm/admin windows keep their designed fixed sizes.
fn window_state_path() -> Option<std::path::PathBuf> {
    config_root_dir().map(|dir| dir.join("window_state.json"))
}

fn clamp_terminal_size(width: f64, height: f64) -> Option<(f64, f64)> {
    if !width.is_finite() || !height.is_finite() {
        return None;
    }
    let clamp = |value: f64, min: f64| value.max(min).min(10_000.0);
    Some((
        clamp(width, TERMINAL_MIN_SIZE.0),
        clamp(height, TERMINAL_MIN_SIZE.1),
    ))
}

fn parse_terminal_size(raw: &str) -> Option<(f64, f64)> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let terminal = value.get("terminal")?;
    let width = terminal.get("width")?.as_f64()?;
    let height = terminal.get("height")?.as_f64()?;
    clamp_terminal_size(width, height)
}

fn remembered_terminal_size(app: &tauri::AppHandle) -> (f64, f64) {
    let saved = window_state_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| parse_terminal_size(&raw))
        .unwrap_or(TERMINAL_DEFAULT_SIZE);
    // A size saved on a bigger (or now-disconnected) display must not create
    // a window larger than the screen it opens on.
    let available = app.primary_monitor().ok().flatten().and_then(|monitor| {
        let scale = monitor.scale_factor();
        (scale > 0.0).then(|| {
            (
                monitor.size().width as f64 / scale,
                monitor.size().height as f64 / scale,
            )
        })
    });
    match available {
        Some((max_width, max_height)) => (saved.0.min(max_width), saved.1.min(max_height)),
        None => saved,
    }
}

fn save_terminal_size(width: f64, height: f64) {
    let Some((width, height)) = clamp_terminal_size(width, height) else {
        return;
    };
    let Some(path) = window_state_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            tracing::warn!(%error, "cannot create the config directory for window state");
            return;
        }
    }
    let payload = format!(
        "{{\"schema\":1,\"terminal\":{{\"width\":{width},\"height\":{height}}}}}\n"
    );
    // Atomic replace: a crash mid-write must never leave a truncated file
    // that reads back as "no saved size".
    let temp = path.with_extension("json.tmp");
    if let Err(error) = std::fs::write(&temp, payload).and_then(|_| std::fs::rename(&temp, &path)) {
        tracing::warn!(%error, "cannot persist the terminal window size");
    }
}

/// Persist the current logical size of a terminal window (physical pixels
/// divided by the scale factor, so a HiDPI change does not double it).
fn save_terminal_size_from_window(window: &tauri::Window) {
    if !is_terminal_window(window.label()) {
        return;
    }
    #[cfg(target_os = "macos")]
    if window.is_fullscreen().unwrap_or(true) {
        return;
    }
    let scale = window.scale_factor().unwrap_or(1.0);
    let Ok(size) = window.inner_size() else {
        return;
    };
    if scale <= 0.0 || size.width == 0 || size.height == 0 {
        return;
    }
    save_terminal_size(size.width as f64 / scale, size.height as f64 / scale);
}

fn save_terminal_size_from_webview(window: &tauri::WebviewWindow) {
    if !is_terminal_window(window.label()) {
        return;
    }
    #[cfg(target_os = "macos")]
    if window.is_fullscreen().unwrap_or(true) {
        return;
    }
    let scale = window.scale_factor().unwrap_or(1.0);
    let Ok(size) = window.inner_size() else {
        return;
    };
    if scale <= 0.0 || size.width == 0 || size.height == 0 {
        return;
    }
    save_terminal_size(size.width as f64 / scale, size.height as f64 / scale);
}

/// Native config file for a profile. The legacy `"default"` profile keeps the
/// historical `<config>/oh-my-term/desktop.json` path so upgrading never
/// moves or rewrites existing credentials; new profiles get their own
/// directory and are therefore isolated at the file level.
pub(crate) fn config_path_for_profile(profile_id: &str) -> Option<std::path::PathBuf> {
    if profile_id == DEFAULT_PROFILE_ID {
        return config_path();
    }
    config_root_dir().map(|root| {
        root.join("profiles")
            .join(profile_id)
            .join("desktop.json")
    })
}

/// Directory for a profile's sibling native state (agent stores,
/// ssh-known-hosts). Legacy default keeps the top-level location.
pub(crate) fn profile_state_dir(profile_id: &str) -> Option<std::path::PathBuf> {
    if profile_id == DEFAULT_PROFILE_ID {
        return config_root_dir();
    }
    config_root_dir().map(|root| root.join("profiles").join(profile_id))
}

pub(crate) fn read_config_for_profile(profile_id: &str) -> serde_json::Value {
    read_config_at(config_path_for_profile(profile_id).as_deref())
}

pub(crate) fn write_config_for_profile(
    profile_id: &str,
    val: &serde_json::Value,
) -> Result<(), String> {
    write_config_at(config_path_for_profile(profile_id).as_deref(), val)
}

fn profiles_store_path() -> Option<std::path::PathBuf> {
    config_root_dir().map(|root| root.join("profiles.json"))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Strict registry write: 0600 file inside a 0700 directory, unique temp name,
/// fsync, rename, fsync parent. Any failure leaves the previous registry in
/// place (callers mutate a clone first and only swap after this returns Ok).
fn write_profile_registry(reg: &ProfileRegistry) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let path = profiles_store_path().ok_or("no config dir")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let json = omtn_profiles::serialize_registry(reg)?;
    let temporary = path.with_extension(format!(
        "json.tmp.{}-{}",
        std::process::id(),
        CONFIG_WRITE_GEN.fetch_add(1, Ordering::Relaxed),
    ));
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|e| e.to_string())?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::create(&temporary).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, json.as_bytes()).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
    }
    Ok(())
}

/// Load the registry, or migrate the pre-profile single `web_base_url` into a
/// legacy `"default"` profile on first run. A damaged registry is an ERROR
/// (fail-closed) — it is never silently treated as a fresh install.
/// The registry is shared with mobile, which implements `logical_prefix`;
/// desktop does not. Accepting that mode here would fall through to the
/// DEFAULT WebView store (`profile_webview_data_dir` returns None).
fn validate_desktop_registry(reg: &ProfileRegistry) -> Result<(), String> {
    for profile in &reg.profiles {
        if profile.storage_mode == StorageMode::LogicalPrefix {
            return Err(format!(
                "profile {:?} uses logical_prefix, which this desktop build does not support",
                profile.id
            ));
        }
        if profile.direct_device.is_some()
            || profile.lifecycle_state == omtn_profiles::LifecycleState::Deleting
        {
            continue;
        }
        // The shared registry core accepts http; the desktop shell's policy
        // is stricter (https in release, loopback http in debug). Re-check on
        // EVERY load, so a hand-edited or restored registry cannot bypass the
        // rule the onboarding/create path enforced.
        let normalized = shell_config::normalize_web_base_url(
            &profile.web_base_url,
            cfg!(debug_assertions),
        )
        .map_err(|error| format!("profile {:?}: {error}", profile.id))?;
        if normalized != profile.web_base_url {
            return Err(format!(
                "profile {:?} server URL is not normalized ({:?} != {:?})",
                profile.id, profile.web_base_url, normalized
            ));
        }
    }
    Ok(())
}

fn load_or_migrate_profile_registry() -> Result<ProfileRegistry, String> {
    // Re-entrant cleanup of any root-level legacy network-token secret on every boot,
    // regardless of whether profiles.json exists yet.
    if let Some(root) = config_root_dir() {
        let legacy_token = root.join("network-token");
        if let Err(err) = std::fs::remove_file(&legacy_token) {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %legacy_token.display(),
                    %err,
                    "omtn: could not remove legacy network-token (will retry next start)"
                );
            }
        }
    }
    let path = profiles_store_path().ok_or("no config dir")?;
    if path.is_file() {
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let (reg, migrated) = omtn_profiles::parse_registry_migrating(&raw)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        validate_desktop_registry(&reg)?;
        if migrated {
            // Persist Deleting tombstones immediately so resume_pending_profile_deletes
            // purges legacy network partition dirs & macOS WKWebsiteDataStore.
            write_profile_registry(&reg)?;
        }
        return Ok(reg);
    }
    // A readable-but-corrupt legacy config is an ERROR, never "fresh
    // install": the existing default-profile WebView storage (JWT, keys,
    // IndexedDB) would otherwise be silently re-bootstrapped against a new
    // server entered on the onboarding form.
    let legacy_path = config_path();
    let legacy_cfg = try_read_config_value_at(legacy_path.as_deref())
        .map_err(|e| format!("legacy config is unusable: {e}"))?;
    // Missing = no stored URL. PRESENT but non-string is damage, not a fresh
    // install: treating it as absent would re-bootstrap an install that may
    // still hold a JWT in the default WebView store.
    let mut legacy_raw = None;
    for key in ["web_base_url", "server_url"] {
        match legacy_cfg.get(key) {
            None => {}
            Some(serde_json::Value::String(value)) => {
                legacy_raw = Some(value.clone());
                break;
            }
            Some(_) => {
                return Err(format!("legacy config field {key} is not a string"));
            }
        }
    }
    let legacy = match legacy_raw {
        Some(raw) => Some(
            shell_config::normalize_web_base_url(&raw, cfg!(debug_assertions)).map_err(|e| {
                // A readable legacy config with an unusable URL must NOT be
                // treated as a fresh install: doing so would let a later
                // bootstrap point the OLD WebView/JWT/keys at a new server.
                format!("legacy web_base_url is not migratable: {e}")
            })?,
        ),
        None => None,
    };
    // Any pre-existing legacy config (even one without a URL) means this is
    // NOT a virgin install; bootstrap then goes through the native confirm
    // gate instead of the silent 0 → 1 path.
    let had_legacy_config = legacy_path.as_deref().is_some_and(std::path::Path::exists);
    let reg = omtn_profiles::migrate_legacy(legacy.as_deref(), had_legacy_config, now_unix())?;
    validate_desktop_registry(&reg)?;
    write_profile_registry(&reg)?;
    Ok(reg)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowRole {
    Terminal,
    Admin,
    OAuth,
}

#[derive(Clone, Debug)]
struct WindowBinding {
    instance_id: u64,
    profile_id: String,
    role: WindowRole,
}

/// Process-wide profile state. The registry mutex is held only for the
/// read-modify-write + synchronous file write, never across an await.
struct ProfilesState {
    registry: std::sync::Mutex<ProfileRegistry>,
    bindings: std::sync::Mutex<std::collections::HashMap<String, WindowBinding>>,
    next_instance_id: std::sync::atomic::AtomicU64,
    /// Terminal labels are process-unique and never reused (issue #18).
    /// Reusing a closed label let a late Destroyed event — or two concurrent
    /// open commands picking the same "first free" slot — clear/overwrite the
    /// binding of a DIFFERENT profile's freshly built window.
    next_terminal_seq: std::sync::atomic::AtomicU64,
    pending_account: std::sync::Mutex<Option<Profile>>,
    pending_account_window: std::sync::Mutex<Option<String>>,
    split_windows: std::sync::Mutex<std::collections::HashMap<String, SplitWindowHistory>>,
    /// Serializes profile create/delete with window creation. Every path
    /// that resolves a profile and binds a business window holds this from
    /// the registry re-check through `bind_window`; deletion holds it from
    /// `mark_deleting` through the purge. Without it a window can be bound
    /// after the "no windows left" check and survive into a purged profile.
    lifecycle: std::sync::Mutex<()>,
    /// Last title the renderer pushed through `shell_set_window_title`. The
    /// native profile prefix is part of the final title, so the renderer's
    /// own label (the active session name) has to be kept aside and
    /// recomposed after a rename — otherwise the next renderer sync would
    /// drop the profile context again.
    renderer_titles: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl ProfilesState {
    fn new(reg: ProfileRegistry) -> Self {
        ProfilesState {
            registry: std::sync::Mutex::new(reg),
            bindings: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_instance_id: std::sync::atomic::AtomicU64::new(1),
            next_terminal_seq: std::sync::atomic::AtomicU64::new(2),
            pending_account: std::sync::Mutex::new(None),
            pending_account_window: std::sync::Mutex::new(None),
            split_windows: std::sync::Mutex::new(std::collections::HashMap::new()),
            lifecycle: std::sync::Mutex::new(()),
            renderer_titles: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn set_renderer_title(&self, label: &str, title: &str) {
        self.renderer_titles
            .lock()
            .unwrap()
            .insert(label.to_string(), title.to_string());
    }

    fn renderer_title(&self, label: &str) -> Option<String> {
        self.renderer_titles.lock().unwrap().get(label).cloned()
    }

    fn snapshot(&self) -> ProfileRegistry {
        self.registry.lock().unwrap().clone()
    }

    /// Assign a never-reused instance id to a newly created window. Reusing a
    /// closed window's LABEL therefore never resurrects its old identity.
    fn bind_window(&self, label: &str, profile_id: &str, role: WindowRole) -> u64 {
        use std::sync::atomic::Ordering;
        let instance_id = self.next_instance_id.fetch_add(1, Ordering::Relaxed);
        self.bindings.lock().unwrap().insert(
            label.to_string(),
            WindowBinding {
                instance_id,
                profile_id: profile_id.to_string(),
                role,
            },
        );
        instance_id
    }

    fn forget_window(&self, label: &str) {
        self.bindings.lock().unwrap().remove(label);
        self.renderer_titles.lock().unwrap().remove(label);
    }

    fn binding(&self, label: &str) -> Option<WindowBinding> {
        self.bindings.lock().unwrap().get(label).cloned()
    }

    /// Atomically apply a registry mutation: validate + persist a clone, then
    /// swap the in-memory copy. A failed write leaves memory untouched.
    fn mutate<R>(
        &self,
        f: impl FnOnce(&mut ProfileRegistry) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.registry.lock().unwrap();
        let mut next = guard.clone();
        let out = f(&mut next)?;
        omtn_profiles::validate_registry(&next)?;
        write_profile_registry(&next)?;
        *guard = next;
        Ok(out)
    }
}

/// Profile bound to a window. Returns None for native-only windows and for a
/// window that was never bound (native code always binds business windows at
/// creation).
fn window_profile_id(window: &tauri::WebviewWindow) -> Option<String> {
    profile_id_for_label(window.app_handle(), window.label())
}

/// Label-based lookup for commands that receive a `tauri::Webview` rather
/// than a window (ssh_install's channel-bearing commands).
fn profile_id_for_label(app: &tauri::AppHandle, label: &str) -> Option<String> {
    app.state::<ProfilesState>()
        .binding(label)
        .map(|b| b.profile_id)
}

pub(crate) fn require_profile_for_label(
    app: &tauri::AppHandle,
    label: &str,
) -> Result<Profile, String> {
    profile_id_for_label(app, label)
        .and_then(|id| find_profile(&app.state::<ProfilesState>().snapshot(), &id).cloned())
        .ok_or_else(|| format!("window {label} is not bound to an active profile"))
}

pub(crate) fn window_profile(window: &tauri::WebviewWindow) -> Option<Profile> {
    let profile_id = window_profile_id(window)?;
    let state = window.app_handle().state::<ProfilesState>();
    find_profile(&state.snapshot(), &profile_id).cloned().or_else(|| {
        if !window.label().starts_with("terminal-login-")
            || state.pending_account_window.lock().unwrap().as_deref() != Some(window.label())
        {
            return None;
        }
        state.pending_account.lock().unwrap().as_ref()
            .filter(|candidate| candidate.id == profile_id).cloned()
    })
}

/// Same as `window_profile` but errors when the window is unbound. Business
/// commands that persist per-profile state use this so a missing binding is a
/// hard failure, never a silent write into the legacy default store.
fn require_window_profile(window: &tauri::WebviewWindow) -> Result<Profile, String> {
    window_profile(window).ok_or_else(|| {
        format!(
            "window {} is not bound to an active profile",
            window.label()
        )
    })
}

fn resolve_identity_window_profile_id(
    label: &str,
    binding: Option<&WindowBinding>,
    registry: &ProfileRegistry,
    resolved_window_profile: Option<&Profile>,
) -> Result<String, String> {
    if let Some(profile) = resolved_window_profile {
        return Ok(profile.id.clone());
    }
    if registry.profiles.is_empty()
        && binding.is_some_and(|b| b.role == WindowRole::Terminal && b.profile_id == DEFAULT_PROFILE_ID)
    {
        return Ok(DEFAULT_PROFILE_ID.to_string());
    }
    Err(format!("window {label} is not bound to an active profile"))
}

/// Resolve the owning profile ID for desktop identity commands.
///
/// Matches `serve_entry` / `onboarding_*`: on a virgin install with zero
/// profiles, `"main"` is legitimately bound to `DEFAULT_PROFILE_ID` before the
/// first account or direct device is created, so reading the global SSH public
/// key in the Add Device (Direct) wizard must succeed instead of failing with
/// `"window main is not bound to an active profile"`. Once any profile (or
/// tombstone) exists, or for any non-terminal/unbound window, this still fails
/// closed identically to `require_window_profile`.
pub(crate) fn identity_window_profile_id(window: &tauri::WebviewWindow) -> Result<String, String> {
    let state = window.app_handle().state::<ProfilesState>();
    let binding = state.binding(window.label());
    let registry = state.snapshot();
    let profile = window_profile(window);
    resolve_identity_window_profile_id(
        window.label(),
        binding.as_ref(),
        &registry,
        profile.as_ref(),
    )
}

/// Deliver an app event payload to exactly ONE WebView (issue #18).
///
/// `AppHandle::emit_to(label, ...)` only filters LOOPBACK callbacks by
/// target: Tauri still evaluates the emit script — payload included — in
/// every WebView that has ANY listener registered for that event name, even
/// when the filtered listener-id list is empty. A page in another profile
/// could therefore observe the payload by registering a listener for the
/// same event name. This helper evals a CustomEvent dispatch in the target
/// window only; `__omtListenEvent` (tauri_ws.js) runs the local handlers.
pub(crate) fn emit_to_window(
    app: &tauri::AppHandle,
    label: &str,
    event: &str,
    payload: impl serde::Serialize,
) {
    use tauri::Manager;
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let (Ok(event), Ok(payload)) = (serde_json::to_string(event), serde_json::to_string(&payload))
    else {
        return;
    };
    // Both interpolations are JSON literals (event = string, payload =
    // object/null), which are valid JS expressions. The init script installs
    // the dispatcher in every desktop business window — including windows
    // still running an OLD omta bundle, whose `event.listen` calls are
    // wrapped to feed the same per-window handler table. NEVER fall back to
    // `AppHandle::emit_to`: that evaluates the payload script in every
    // WebView that registered the event name, across profiles.
    let script = format!(
        "(function(){{try{{var f=window.__omtDispatchNativeEvent;if(f)f({event},{payload});}}catch(e){{console.error('omt native event dispatch:',e);}}}})()"
    );
    let _ = window.eval(&script);
}
/// True when the platform can actually partition persistent WebView storage
/// for non-default profiles. On macOS this needs 14+ (WKWebsiteDataStore
/// custom stores); older systems would silently share one store across
/// profiles, so profile creation/opening fails closed there.
fn multi_profile_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_major_version().is_some_and(|major| major >= 14)
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

#[cfg(target_os = "macos")]
fn macos_major_version() -> Option<u32> {
    let out = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let version = String::from_utf8(out.stdout).ok()?;
    version.trim().split('.').next()?.parse().ok()
}

/// Stable 16-byte WKWebsiteDataStore identifier. Wry ignores
/// `data_directory` on macOS; only this identifier selects a custom store,
/// so every window of one profile (terminal/admin/OAuth) must use the same
/// value and the default profile must keep using the system default store.
#[cfg(any(test, target_os = "macos"))]
fn profile_data_store_identifier(profile_id: &str) -> [u8; 16] {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(format!("omtn-desktop-webview:{profile_id}").as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

fn profile_webview_data_dir(
    app: &tauri::AppHandle,
    profile: &Profile,
) -> Result<Option<std::path::PathBuf>, String> {
    if profile.storage_mode != StorageMode::WebviewPartition {
        return Ok(None);
    }
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("profiles")
        .join(&profile.id)
        .join("webview");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(Some(dir))
}

/// Isolated WebView store for a native trust surface (sensitive-confirm,
/// ssh-creds). These windows are not bound to a business profile and must
/// not share the default profile's partition: same-origin localStorage would
/// otherwise be readable by the confirm/credential page.
pub(crate) fn native_surface_data_dir(
    app: &tauri::AppHandle,
    name: &str,
) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("profiles")
        .join(name)
        .join("webview");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Remove one profile's native + WebView state. Called only after windows are
/// closed and the registry entry is in the Deleting state. Never touches
/// user-owned files outside these two shell-owned directories. Returns Err
/// when a directory could not be removed (Windows WebView2 may still hold
/// files); the tombstone then survives to the next start, which resumes the
/// purge — the profile never becomes visible again.
fn purge_profile_state(app: &tauri::AppHandle, profile_id: &str) -> Result<(), String> {
    if profile_id == DEFAULT_PROFILE_ID {
        return Ok(());
    }
    if let Some(dir) = config_root_dir().map(|r| r.join("profiles").join(profile_id)) {
        if dir.exists() {
            std::fs::remove_dir_all(&dir)
                .map_err(|e| format!("cannot purge {}: {e}", dir.display()))?;
        }
    }
    let data = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("cannot resolve app data dir for purge: {e}"))?;
    let dir = data.join("profiles").join(profile_id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("cannot purge {}: {e}", dir.display()))?;
    }
    Ok(())
}

async fn apply_confirmed_profile_delete(
    app: &tauri::AppHandle,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let profile_id = payload["profile_id"]
        .as_str()
        .ok_or_else(|| "missing profile_id".to_string())?;
    let state = app.state::<ProfilesState>();
    // One lifecycle boundary: no window can be bound to this profile from
    // `mark_deleting` until the purge finishes, and any create already in
    // flight has completed (and is therefore visible below).
    let _lifecycle = state.lifecycle.lock().unwrap();
    if profile_id == DEFAULT_PROFILE_ID {
        let was_web_account = find_profile(&state.snapshot(), DEFAULT_PROFILE_ID)
            .is_some_and(|p| p.direct_device.is_none());
        let main_bound_to_default = state
            .binding("main")
            .is_some_and(|b| b.profile_id == DEFAULT_PROFILE_ID);
        // Remove native credential/trust files BEFORE removing the registry
        // entry so any I/O error aborts and allows the user to retry cleanly.
        let auth_path = workspace_auth_path(DEFAULT_PROFILE_ID)?;
        match std::fs::remove_file(&auth_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to remove default workspace-auth ({}): {e}",
                    auth_path.display()
                ));
            }
        }
        let trust_path = workspace_trust_path(DEFAULT_PROFILE_ID)?;
        match std::fs::remove_file(&trust_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to remove default workspace-known-hosts ({}): {e}",
                    trust_path.display()
                ));
            }
        }
        state.mutate(omtn_profiles::remove_legacy_default)?;
        let _ = clear_legacy_default_web_base_url();
        ws_proxy::close_connections_for_profile(profile_id);
        peer::close_profile_sessions(app, profile_id);
        proxy_config::forget_profile_proxy_credentials(profile_id);
        let secondary_labels: Vec<String> = app
            .webview_windows()
            .into_keys()
            .filter(|label| {
                label != "main"
                    && state
                        .binding(label)
                        .is_some_and(|b| b.profile_id == profile_id)
            })
            .collect();
        let mut cleared_default_webview = false;
        let clear_js = "try{localStorage.removeItem('omt_server_url');localStorage.removeItem('omt_jwt_token');}catch(_){}";
        if was_web_account && main_bound_to_default {
            if let Some(main_win) = app.get_webview_window("main") {
                let _ = main_win.eval(clear_js);
                cleared_default_webview = true;
            }
        }
        for label in secondary_labels {
            if let Some(window) = app.get_webview_window(&label) {
                if was_web_account {
                    let _ = window.eval(clear_js);
                    cleared_default_webview = true;
                }
                let _ = window.close();
            }
        }
        if was_web_account && !cleared_default_webview {
            // No open window is currently attached to the `default_legacy` WebView
            // partition (e.g. main is bound to another account). Leave a pending
            // scrub marker so the next `default_legacy` WebView clears stale JWT
            // and server_url before app.js reads localStorage.
            if let Some(flag_path) = default_legacy_clear_flag_path() {
                let _ = std::fs::write(&flag_path, b"1");
            }
        }
        emit_to_window(app, "main", "workspace-profiles-changed", serde_json::json!({}));
        emit_to_window(app, "profile-switcher", "workspace-profiles-changed", serde_json::json!({}));
        tracing::info!(profile = %profile_id, "omtn: legacy default profile removed");
        return Ok(());
    }
    // Phase 1: revoke first. Every access path already requires an ACTIVE
    // profile, so a Deleting tombstone makes existing windows fail closed
    // even if the platform delays their destroy.
    state.mutate(|reg| omtn_profiles::mark_deleting(reg, profile_id))?;
    ws_proxy::close_connections_for_profile(profile_id);
    peer::close_profile_sessions(app, profile_id);
    emit_to_window(app, "main", "workspace-profiles-changed", serde_json::json!({}));
    emit_to_window(app, "profile-switcher", "workspace-profiles-changed", serde_json::json!({}));
    proxy_config::forget_profile_proxy_credentials(profile_id);
    // Phase 2: destroy every window bound to it. `destroy()` (unlike `close()`)
    // skips `CloseRequested`, where "main" would otherwise hide-to-tray or exit
    // the app instead of releasing its WebView data store.
    let labels: Vec<String> = app
        .webview_windows()
        .into_keys()
        .filter(|label| {
            state
                .binding(label)
                .is_some_and(|b| b.profile_id == profile_id)
        })
        .collect();
    let closed_main = labels.iter().any(|l| l == "main");
    for label in labels {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
        }
    }
    // Destroyed is asynchronous on some platforms; give it a bounded grace
    // period. On a timeout the tombstone stays: startup reconciliation
    // finishes the purge, and the profile is already hidden/revoked.
    let mut still_open = Vec::new();
    for _ in 0..80 {
        still_open = app
            .webview_windows()
            .into_keys()
            .filter(|label| {
                state
                    .binding(label)
                    .is_some_and(|b| b.profile_id == profile_id)
            })
            .collect();
        if still_open.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if !still_open.is_empty() {
        return Err(format!(
            "profile {profile_id} is marked for deletion but its windows are still open ({}); the purge will resume on next start",
            still_open.join(", ")
        ));
    }
    // Phase 3: purge native + WebView state. A failure keeps the tombstone;
    // startup resumes and phase 4 never runs on a partial purge.
    purge_profile_state(app, profile_id)?;
    // The lifecycle guard must not be held across the async macOS store
    // deletion; the tombstone is already persisted, so no window can be
    // bound to this profile while we wait.
    drop(_lifecycle);
    // Phase 3b (macOS): Wry selects a custom WKWebsiteDataStore by the
    // profile-derived UUID. Deleting the directories alone leaves cookies,
    // localStorage and IndexedDB in the system store, so the "deleted"
    // profile's login state would survive. Only after this succeeds may the
    // tombstone go away.
    #[cfg(target_os = "macos")]
    match macos_major_version() {
        // The API is macOS 14+. An older system (a tombstone restored from a
        // newer machine) never created a custom store, so directory removal
        // above is complete and calling the selector would be unsafe.
        Some(major) if major >= 14 => {
            app.remove_data_store(profile_data_store_identifier(profile_id))
                .await
                .map_err(|error| format!("cannot remove WebView data store: {error}"))?;
        }
        Some(_) => {}
        // Version probe failed: a custom store MIGHT exist and we cannot
        // remove it. Keep the tombstone so a later start retries.
        None => {
            return Err(
                "cannot determine macOS version; profile data store cleanup is pending"
                    .to_string(),
            );
        }
    }
    // Phase 4: remove the tombstone.
    state.mutate(|reg| omtn_profiles::finish_delete(reg, profile_id))?;
    // If "main" was bound to the removed profile: restore the unified workspace
    // window on a remaining active profile (without stealing focus from an open
    // account switcher), or open the switcher if no profiles remain.
    if closed_main {
        let next_registry = state.snapshot();
        if let Some(fallback_id) = omtn_profiles::default_profile_id(&next_registry) {
            if let Err(err) = recreate_main_workspace_window(app, &fallback_id) {
                tracing::warn!(%err, "omtn: could not recreate main window after profile removal");
            } else if let Some(picker) = app.get_webview_window("profile-switcher") {
                let _ = picker.set_focus();
            }
        } else {
            let _ = show_profile_picker(app, false, None);
        }
    }
    for (label, _) in app.webview_windows() {
        if is_terminal_window(&label) || label == "profile-switcher" {
            emit_to_window(app, &label, "workspace-profiles-changed", serde_json::json!({}));
        }
    }
    tracing::info!(profile = %profile_id, "omtn: profile deleted");
    Ok(())
}

#[cfg(target_os = "macos")]
fn workspace_title_bar<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    builder: tauri::WebviewWindowBuilder<'a, R, M>,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .initialization_script("window.__OMT_MAC_OVERLAY__ = true;")
}

fn recreate_main_workspace_window(
    app: &tauri::AppHandle,
    profile_id: &str,
) -> Result<(), String> {
    if app.get_webview_window("main").is_some() {
        return Ok(());
    }
    let state = app.state::<ProfilesState>();
    let registry = state.snapshot();
    let profile = find_profile(&registry, profile_id)
        .ok_or_else(|| "fallback profile is no longer active".to_string())?
        .clone();
    state.bind_window("main", &profile.id, WindowRole::Terminal);
    let startup_url = tauri::WebviewUrl::App(terminal_app_path(None).into());
    let main_title = profile_window_title(&registry, Some(&profile), false);
    let (initial_width, initial_height) = remembered_terminal_size(app);
    let (native_theme, bg_color) = initial_window_theme_and_bg();
    let mut wb = tauri::WebviewWindowBuilder::new(app, "main", startup_url)
        .title(main_title)
        .background_color(bg_color)
        .theme(Some(native_theme))
        .disable_drag_drop_handler()
        .inner_size(initial_width, initial_height)
        .min_inner_size(800.0, 600.0)
        .initialization_script("window.__OMT_NORMAL_WINDOW__ = 'main'; window.__OMT_WINDOW_LABEL__ = 'main';")
        .initialization_script(desktop_shell_init_script(Some(&profile)))
        .on_navigation(|nav_url| {
            if !allows_local_app_navigation(nav_url) {
                tracing::warn!("main window blocked navigation to: {nav_url}");
                return false;
            }
            true
        });
    #[cfg(target_os = "macos")]
    {
        wb = workspace_title_bar(wb);
    }
    if let Some(dir) = profile_webview_data_dir(app, &profile)? {
        wb = wb.data_directory(dir);
    }
    #[cfg(target_os = "macos")]
    if profile.id != DEFAULT_PROFILE_ID {
        wb = wb.data_store_identifier(profile_data_store_identifier(&profile.id));
    }
    let browser_args = crate::proxy_config::webview_browser_args_for_profile(&profile.id);
    crate::proxy_config::note_window_webview_args("main", &browser_args);
    if !browser_args.is_empty() {
        wb = wb.additional_browser_args(&browser_args);
    }
    let window = wb.build().map_err(|e| e.to_string())?;
    configure_windows_webview(&window);
    Ok(())
}

/// Resume deletions interrupted by a crash / locked WebView state. Called
/// once at startup after the registry is loaded.
fn reconcile_pending_profile_deletions(app: &tauri::AppHandle) {
    let state = app.state::<ProfilesState>();
    let pending = omtn_profiles::pending_deletions(&state.snapshot());
    for profile_id in pending {
        // Startup runs on the main thread, where awaiting the WKWebView data
        // store removal would deadlock. Resume the whole purge in a task;
        // the tombstone keeps the profile hidden until it finishes.
        #[cfg(target_os = "macos")]
        {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                match macos_major_version() {
                    Some(major) if major >= 14 => {
                        match app
                            .remove_data_store(profile_data_store_identifier(&profile_id))
                            .await
                        {
                            Ok(()) => {}
                            Err(error) => {
                                tracing::warn!(
                                    profile = %profile_id,
                                    error = %error,
                                    "omtn: profile WebView store removal still blocked"
                                );
                                return;
                            }
                        }
                    }
                    Some(_) => {}
                    None => {
                        // Keep the tombstone; retry on a later start.
                        tracing::warn!(
                            profile = %profile_id,
                            "omtn: macOS version unknown; profile data store cleanup pending"
                        );
                        return;
                    }
                }
                let state = app.state::<ProfilesState>();
                match purge_profile_state(&app, &profile_id) {
                    Ok(()) => {
                        let _ = state.mutate(|reg| {
                            omtn_profiles::finish_delete(reg, &profile_id)
                        });
                        tracing::info!(profile = %profile_id, "omtn: resumed profile deletion");
                    }
                    Err(error) => {
                        tracing::warn!(
                            profile = %profile_id,
                            error,
                            "omtn: profile purge still blocked"
                        );
                    }
                }
            });
        }
        #[cfg(not(target_os = "macos"))]
        match purge_profile_state(app, &profile_id) {
            Ok(()) => {
                let _ = state.mutate(|reg| omtn_profiles::finish_delete(reg, &profile_id));
                tracing::info!(profile = %profile_id, "omtn: resumed profile deletion");
            }
            Err(error) => {
                tracing::warn!(profile = %profile_id, error, "omtn: profile purge still blocked");
            }
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
struct ProfileView {
    id: String,
    name: String,
    color: String,
    host: String,
    web_base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    direct_device: Option<omtn_profiles::DirectDevice>,
    storage_mode: &'static str,
    /// Opened on startup (the switcher's default badge).
    is_default: bool,
    /// The legacy profile: owns the migrated storage and cannot be deleted.
    is_builtin: bool,
    needs_sign_in: bool,
}

fn profile_view(profile: &Profile, registry: &ProfileRegistry) -> ProfileView {
    let info = shell_profile_info(profile);
    ProfileView {
        id: profile.id.clone(),
        name: profile.name.clone(),
        color: profile.color.clone(),
        host: info.host,
        web_base_url: profile.web_base_url.clone(),
        direct_device: profile.direct_device.clone(),
        storage_mode: if profile.storage_mode.is_legacy() {
            "default_legacy"
        } else {
            "webview_partition"
        },
        is_default: omtn_profiles::default_profile_id(registry).as_deref() == Some(profile.id.as_str()),
        is_builtin: profile.id == DEFAULT_PROFILE_ID,
        needs_sign_in: profile.direct_device.is_none()
            && workspace_auth(&profile.id).is_err(),
    }
}

/// Business pages may only see THEIR OWN profile (issue #18 §5.3). The full
/// list is served exclusively to the native trusted switcher window.
#[tauri::command]
fn profile_current(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<ProfileView>, String> {
    let registry = app.state::<ProfilesState>().snapshot();
    Ok(window_profile(&window).map(|p| profile_view(&p, &registry)))
}

/// Switcher-only: the full active list.
#[tauri::command]
fn profile_list(app: tauri::AppHandle) -> Result<Vec<ProfileView>, String> {
    let state = app.state::<ProfilesState>();
    let registry = state.snapshot();
    Ok(omtn_profiles::active_profiles(&registry)
        .into_iter()
        .map(|profile| profile_view(profile, &registry))
        .collect())
}

fn workspace_profile(window: &tauri::WebviewWindow, profile_id: &str) -> Result<Profile, String> {
    if !is_terminal_window(window.label()) {
        return Err("the workspace profile is only available to terminal windows".into());
    }
    if window.label() != "main" {
        require_window_profile(window)?;
    }
    find_profile(&window.app_handle().state::<ProfilesState>().snapshot(), profile_id)
        .cloned()
        .ok_or_else(|| "profile is no longer active".into())
}

fn workspace_profile_or_owner(window: &tauri::WebviewWindow, profile_id: &str) -> Result<Profile, String> {
    if let Some(owner) = window_profile(window) {
        if owner.id == profile_id {
            return Ok(owner);
        }
    }
    workspace_profile(window, profile_id)
}

static DESKTOP_PROFILE_AUTH_GEN: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::OnceLock::new();

static DESKTOP_LAST_RENEW_ATTEMPT: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
> = std::sync::OnceLock::new();

fn desktop_profile_auth_gen(profile_id: &str) -> u64 {
    DESKTOP_PROFILE_AUTH_GEN
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(profile_id)
        .copied()
        .unwrap_or(0)
}

fn bump_desktop_profile_auth_gen(profile_id: &str) {
    let mut map = DESKTOP_PROFILE_AUTH_GEN
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(profile_id.to_string()).or_insert(0);
    *entry = entry.wrapping_add(1);
    if let Some(renew_map) = DESKTOP_LAST_RENEW_ATTEMPT.get() {
        renew_map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(profile_id);
    }
}

fn should_attempt_desktop_renew(profile_id: &str) -> bool {
    let mut map = DESKTOP_LAST_RENEW_ATTEMPT
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if let Some(prev) = map.get(profile_id) {
        if now.duration_since(*prev) < std::time::Duration::from_secs(6 * 3600) {
            return false;
        }
    }
    map.insert(profile_id.to_string(), now);
    true
}

fn workspace_auth_path(profile_id: &str) -> Result<std::path::PathBuf, String> {
    Ok(profile_state_dir(profile_id).ok_or("profile has no state directory")?.join("workspace-auth"))
}

fn workspace_auth(profile_id: &str) -> Result<String, String> {
    std::fs::read_to_string(workspace_auth_path(profile_id)?)
        .map_err(|_| "profile needs sign-in".to_string())
}

async fn workspace_account_direct_endpoint(
    profile: &Profile,
    id: &str,
) -> Result<omtn_profiles::DirectDevice, String> {
    if profile.direct_device.is_some() {
        return Err("invalid account direct device".into());
    }
    let gen_before = desktop_profile_auth_gen(&profile.id);
    let token = workspace_auth(&profile.id)?;
    let proxy = crate::proxy_config::egress_for_updater_for(&profile.id);
    let endpoint = omtn_direct::fetch_account_direct_endpoint(
        &profile.web_base_url, &token, id, &proxy,
    ).await?;
    if desktop_profile_auth_gen(&profile.id) != gen_before || workspace_auth(&profile.id).is_err() {
        return Err("account context changed while opening the direct device".into());
    }
    Ok(endpoint)
}

/// The renderer may sync only the credential for its bound profile.
#[tauri::command]
fn profile_workspace_sync(window: tauri::WebviewWindow, token: Option<String>) -> Result<(), String> {
    let profile = require_window_profile(&window)?;
    if profile.direct_device.is_some() {
        return Ok(());
    }
    let path = workspace_auth_path(&profile.id)?;
    match token {
        Some(token) if !token.is_empty() && token.len() <= 8192
            && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')) =>
        {
            let app = window.app_handle();
            let state = app.state::<ProfilesState>();
            let _lifecycle = state.lifecycle.lock().unwrap();
            let mut pending = state.pending_account.lock().unwrap();
            if state.binding(window.label()).is_none() {
                return Err("profile sign-in expired".into());
            }
            let commit = window.label().starts_with("terminal-login-")
                && state.pending_account_window.lock().unwrap().as_deref() == Some(window.label())
                && pending.as_ref().is_some_and(|draft| draft == &profile);
            if !commit && find_profile(&state.snapshot(), &profile.id).is_none() {
                return Err("profile sign-in expired".into());
            }
            let prev_token = workspace_auth(&profile.id).ok();
            agent::write_bytes_0600(&path, token.as_bytes())?;
            if prev_token.as_deref() != Some(token.as_str()) {
                bump_desktop_profile_auth_gen(&profile.id);
            }
            if commit {
                if let Err(error) = write_web_base_url_for(&profile.id, &profile.web_base_url).and_then(|()| {
                    state.mutate(|registry| {
                        omtn_profiles::add_profile(
                            registry, profile.id.clone(), &profile.name, &profile.web_base_url,
                            profile.storage_mode, now_unix(),
                        )?;
                        registry.bootstrap_completed = true;
                        Ok(())
                    })
                }) {
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                *pending = None;
                state.pending_account_window.lock().unwrap().take();
            }
            drop(pending);
            drop(_lifecycle);
            if window.label().starts_with("terminal-login-") {
                if commit && profile.id == DEFAULT_PROFILE_ID {
                    if let Some(main) = app.get_webview_window("main") {
                        let _ = main.reload();
                    }
                }
                let _ = window.close();
            }
        }
        None => {
            bump_desktop_profile_auth_gen(&profile.id);
            ws_proxy::close_connections_for_profile(&profile.id);
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        _ => return Err("invalid profile authentication token".into()),
    }
    emit_to_window(window.app_handle(), "main", "workspace-profiles-changed", serde_json::json!({}));
    Ok(())
}

fn workspace_trust_path(profile_id: &str) -> Result<std::path::PathBuf, String> {
    Ok(profile_state_dir(profile_id)
        .ok_or("profile has no state directory")?
        .join("workspace-known-hosts.json"))
}

fn workspace_read_trust(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(data) if data.len() <= 256 * 1024 => Ok(Some(data)),
        Ok(_) => Err("profile trust snapshot is too large".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn update_workspace_trust(
    profile_id: &str,
    update: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<(), String> {
    static TRUST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = TRUST_LOCK.lock().map_err(|error| error.to_string())?;
    let path = workspace_trust_path(profile_id)?;
    let mut known = workspace_read_trust(&path)?.map(|value| serde_json::from_str(&value))
        .transpose().map_err(|error| error.to_string())?.unwrap_or_default();
    update(&mut known);
    let data = serde_json::to_vec(&known).map_err(|error| error.to_string())?;
    if data.len() > 256 * 1024 {
        return Err("profile trust snapshot is too large".into());
    }
    agent::write_bytes_0600(&path, &data)
}

fn is_trust_device_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[tauri::command]
fn profile_workspace_store_trust(window: tauri::WebviewWindow, hosts: String) -> Result<(), String> {
    let profile = require_window_profile(&window)?;
    if profile.direct_device.is_some() {
        return Ok(());
    }
    if hosts.len() > 256 * 1024 {
        return Err("profile trust snapshot is too large".into());
    }
    let entries: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&hosts).map_err(|error| error.to_string())?;
    update_workspace_trust(&profile.id, |known| {
        for (id, pin) in entries {
            if is_trust_device_id(&id) && pin.is_object() {
                known.entry(id).or_insert(pin);
            }
        }
    })
}

#[tauri::command]
fn profile_workspace_clear_trust(window: tauri::WebviewWindow) -> Result<(), String> {
    let profile = require_window_profile(&window)?;
    if profile.direct_device.is_some() {
        return Err("profile has no account trust records".into());
    }
    update_workspace_trust(&profile.id, |known| known.clear())
}

#[tauri::command]
fn profile_workspace_read_trust(window: tauri::WebviewWindow, profile_id: Option<String>) -> Result<Option<String>, String> {
    let profile = match profile_id {
        Some(id) => workspace_profile_or_owner(&window, &id)?,
        None => require_window_profile(&window)?,
    };
    workspace_read_trust(&workspace_trust_path(&profile.id)?)
}

#[tauri::command]
fn profile_workspace_update_trust(
    window: tauri::WebviewWindow,
    profile_id: Option<String>,
    device_id: String,
    pin: Option<serde_json::Value>,
) -> Result<(), String> {
    let profile = match profile_id {
        Some(id) => workspace_profile_or_owner(&window, &id)?,
        None => require_window_profile(&window)?,
    };
    if !is_trust_device_id(&device_id)
        || pin.as_ref().is_some_and(|pin| !pin.is_object())
    {
        return Err("invalid workspace trust record".into());
    }
    if profile.direct_device.is_some() {
        // Direct-device profiles persist pins in page localStorage only; allow
        // revocation (`pin: None`) to succeed as a no-op so trusted-devices.html
        // can remove the localStorage record cleanly.
        if pin.is_none() {
            return Ok(());
        }
        return Err("invalid workspace trust record".into());
    }
    update_workspace_trust(&profile.id, |known| {
        known.insert(device_id, pin.unwrap_or(serde_json::Value::Null));
    })
}

#[tauri::command]
fn profile_workspace_list(window: tauri::WebviewWindow) -> Result<Vec<ProfileView>, String> {
    let own = window_profile_id(&window);
    let registry = window.app_handle().state::<ProfilesState>().snapshot();
    if !is_terminal_window(window.label()) {
        return Err("the workspace profile list is restricted to terminal windows".into());
    }
    Ok(omtn_profiles::active_profiles(&registry).into_iter()
        .filter(|profile| Some(profile.id.as_str()) != own.as_deref()
            && (profile.direct_device.is_some() || workspace_auth(&profile.id).is_ok()))
        .map(|profile| profile_view(profile, &registry)).collect())
}

#[tauri::command]
async fn profile_workspace_request(
    window: tauri::WebviewWindow,
    profile_id: String,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let profile = workspace_profile_or_owner(&window, &profile_id)?;
    if profile.direct_device.is_some() {
        return Err("this profile has no account server".into());
    }
    if !omtn_workspace::allowed_request(&method, &path) {
        return Err("unsupported workspace request".into());
    }
    let gen_before = desktop_profile_auth_gen(&profile.id);
    let token = workspace_auth(&profile.id)?;
    let (status, mut data) = omtn_workspace::account_request(
        &profile.web_base_url, &token, &method, &path, body,
        &crate::proxy_config::egress_for_updater_for(&profile.id),
    ).await?;
    if desktop_profile_auth_gen(&profile.id) != gen_before || workspace_auth(&profile.id).is_err() {
        return Err("account context changed during the workspace request".into());
    }
    if omtn_workspace::is_auth_session_invalid(&method, &path, status, &data) {
        let app = window.app_handle();
        let state = app.state::<ProfilesState>();
        let _lifecycle = state.lifecycle.lock().unwrap();
        if workspace_auth(&profile.id).as_deref() == Ok(token.as_str()) {
            let _ = std::fs::remove_file(workspace_auth_path(&profile.id)?);
            bump_desktop_profile_auth_gen(&profile.id);
            ws_proxy::close_connections_for_profile(&profile.id);
            emit_to_window(app, "main", "workspace-profiles-changed", serde_json::json!({}));
        }
    } else if status.is_success() {
        // Throttled native sliding JWT renewal via dedicated `POST /api/v1/auth/renew`
        // (never exposed to WebView JS; storage write failures are surfaced cleanly).
        if should_attempt_desktop_renew(&profile.id) {
            if let Ok((r_status, r_body)) = omtn_workspace::account_request(
                &profile.web_base_url,
                &token,
                "POST",
                "/api/v1/auth/renew",
                None,
                &crate::proxy_config::egress_for_updater_for(&profile.id),
            )
            .await
            {
                if r_status.is_success() {
                    if let Some(renewed) = r_body
                        .get("token")
                        .and_then(|v| v.as_str())
                        .filter(|t| {
                            !t.is_empty()
                                && t.len() <= 8192
                                && t.bytes().all(|b| {
                                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
                                })
                        })
                    {
                        let app = window.app_handle();
                        let state = app.state::<ProfilesState>();
                        let _lifecycle = state.lifecycle.lock().unwrap();
                        if desktop_profile_auth_gen(&profile.id) == gen_before
                            && workspace_auth(&profile.id).as_deref() == Ok(token.as_str())
                        {
                            let auth_path = workspace_auth_path(&profile.id)?;
                            agent::write_bytes_0600(&auth_path, renewed.as_bytes())
                                .map_err(|e| format!("failed to persist renewed account token: {e}"))?;
                        }
                    }
                }
            }
        }
        // Re-check auth generation AFTER the renewal await so a logout/account switch
        // that raced with renewal never returns stale business data to WebView JS.
        if desktop_profile_auth_gen(&profile.id) != gen_before || workspace_auth(&profile.id).is_err() {
            return Err("account context changed during the workspace request".into());
        }
        if method == "GET" && path.split('?').next() == Some("/auth/status") {
            data = serde_json::json!({
                "user_id": data.get("user_id").cloned().unwrap_or(serde_json::Value::Null),
                "username": data.get("username").cloned().unwrap_or(serde_json::Value::Null),
                "role": data.get("role").cloned().unwrap_or(serde_json::Value::Null),
            });
        }
    }
    Ok(serde_json::json!({ "status": status.as_u16(), "data": data }))
}

/// Build the reachability-probe URL for a candidate omts address. The nginx
/// mount may live under a path (`https://host/omt/`), so the version path is
/// appended to the normalized base rather than resolved against a bare host.
fn probe_version_url(base: &str) -> Result<url::Url, String> {
    let mut url = url::Url::parse(base).map_err(|e| e.to_string())?;
    if url.scheme() != "https" {
        return Err("address must start with https://".to_string());
    }
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    url.join("api/v1/version").map_err(|e| e.to_string())
}

fn https_only_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        // Policy::custom does not inherit reqwest's default hop cap.
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if attempt.url().scheme() == "https" {
            attempt.follow()
        } else {
            attempt.error("redirect to a non-https URL")
        }
    })
}

/// Native reachability probe for the "Add server" form. This MUST NOT be a
/// page `fetch`: that is gated by CORS, and macOS (WKWebView) pages on the
/// custom `tauri://` scheme send `Origin: null`, which omts does not (and
/// should not) allow — every add on macOS failed with "TypeError: Failed to
/// fetch" even though the server was reachable. The native probe also uses
/// the app's configured egress (same decision as the updater), so a custom
/// proxy applies here exactly as it does for updates.
#[tauri::command]
async fn profile_probe_server(
    window: tauri::WebviewWindow,
    url: String,
) -> Result<serde_json::Value, String> {
    if window.label() != "profile-switcher" {
        return Err("profile probe is restricted to the profile switcher".to_string());
    }
    let probe = probe_version_url(&url)?;
    let client = omta_updater::http::apply_egress_async(
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(15))
            .redirect(https_only_redirect_policy()),
        &crate::proxy_config::egress_for_updater(),
    )
    .map_err(|e| e.to_string())?
    .build()
    .map_err(|e| e.to_string())?;
    let response = client
        .get(probe)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    // reqwest's `json` helper needs its `json` feature, which this crate
    // does not enable (default-features = false); parse the body directly.
    let body = response.text().await.map_err(|e| e.to_string())?;
    let value: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let shaped = value.get("protocol_version").and_then(|v| v.as_str()).is_some()
        && value.get("project_version").and_then(|v| v.as_str()).is_some();
    if !shaped {
        return Err("invalid version response".to_string());
    }
    Ok(value)
}

fn should_use_legacy_default(registry: &ProfileRegistry) -> bool {
    registry.profiles.is_empty() && !registry.bootstrap_completed
}

fn allocate_profile_id(registry: &ProfileRegistry) -> (String, &'static str) {
    if should_use_legacy_default(registry) {
        return (DEFAULT_PROFILE_ID.to_string(), "default_legacy");
    }
    let mut id_bytes = [0; 16];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut id_bytes);
    (omtn_profiles::profile_id_from_bytes(&id_bytes), "webview_partition")
}

/// Human-readable direct endpoint summary for native confirmation dialogs.
/// Includes every relay and how its TLS is verified so a relay swap cannot
/// hide behind an unchanged address. DERP-only endpoints omit the placeholder
/// `0.0.0.0:0` / `[::]:0` address and show the relay details instead.
fn direct_device_confirm_summary(device: &omtn_profiles::DirectDevice) -> String {
    omtn_direct::format_endpoint_display(device, false)
}

fn direct_device_update_fields(
    name: &str,
    expected: &omtn_profiles::DirectDevice,
    endpoint: &omtn_profiles::DirectDevice,
) -> Vec<omtn_confirm::ConfirmField> {
    vec![
        omtn_confirm::ConfirmField {
            label: "nc_profile_name".to_string(),
            value: name.to_string(),
            value_is_key: false,
        },
        omtn_confirm::ConfirmField {
            label: "nc_server_current".to_string(),
            value: direct_device_confirm_summary(expected),
            value_is_key: false,
        },
        omtn_confirm::ConfirmField {
            label: "nc_server_new".to_string(),
            value: direct_device_confirm_summary(endpoint),
            value_is_key: false,
        },
        omtn_confirm::ConfirmField {
            label: "nc_peer_fingerprint_remote".to_string(),
            value: if endpoint.fingerprint.is_empty() {
                "nc_direct_tofu_value".to_string()
            } else {
                endpoint.fingerprint.clone()
            },
            value_is_key: endpoint.fingerprint.is_empty(),
        },
    ]
}

#[tauri::command]
async fn profile_create(
    app: tauri::AppHandle,
    name: String,
    url: Option<String>,
    direct_device: Option<omtn_profiles::DirectDevice>,
) -> Result<ProfileView, String> {
    if !multi_profile_supported() {
        return Err(
            "multiple profiles need a WebView storage partition this macOS version \
             does not provide (macOS 14+ required)"
                .to_string(),
        );
    }
    let (validated, target) = match (url, &direct_device) {
        (Some(url), None) => {
            let url = shell_config::normalize_web_base_url(&url, cfg!(debug_assertions))?;
            (Some(url.clone()), url)
        }
        (None, Some(device)) => {
            device.validate()?;
            (None, direct_device_confirm_summary(device))
        }
        _ => return Err("specify a server URL or a direct device".into()),
    };
    let name = omtn_profiles::sanitize_profile_name(&name);
    if name.is_empty() {
        return Err("profile name must not be empty".to_string());
    }
    let registry = app.state::<ProfilesState>().snapshot();
    let (profile_id, storage_mode) = allocate_profile_id(&registry);
    let payload = serde_json::json!({
        "profile_id": profile_id,
        "name": name,
        "url": validated,
        "direct_device": direct_device,
        "storage_mode": storage_mode,
        "defer_account": direct_device.is_none(),
    });
    // Every profile after the 0 → 1 bootstrap re-roots an API trust domain,
    // so it goes through the native confirm window. The trusted switcher page
    // cannot approve its own request: it never learns the confirmation ID.
    let mut fields = vec![
        omtn_confirm::ConfirmField {
            label: "nc_profile_name".to_string(),
            value: name,
            value_is_key: false,
        },
        omtn_confirm::ConfirmField {
            label: if direct_device.is_some() { "nc_device_address" } else { "nc_server_new" }.into(),
            value: target,
            value_is_key: false,
        },
    ];
    if let Some(device) = &direct_device {
        fields.push(omtn_confirm::ConfirmField {
            label: "nc_peer_fingerprint_remote".to_string(),
            value: if device.fingerprint.is_empty() {
                "nc_direct_tofu_value".to_string()
            } else {
                device.fingerprint.clone()
            },
            value_is_key: device.fingerprint.is_empty(),
        });
    }
    let (title, message) = if let Some(device) = &direct_device {
        (
            "nc_direct_profile_title",
            if device.fingerprint.is_empty() {
                "nc_direct_profile_tofu_message"
            } else {
                "nc_direct_profile_message"
            },
        )
    } else {
        ("nc_profile_create_title", "nc_profile_create_message")
    };
    let token = confirm_store().prepare_forced(
        omtn_confirm::ConfirmRequest {
            kind: "profile-create".to_string(),
            title: title.to_string(),
            message: message.to_string(),
            fields,
        },
        payload,
    )?;
    let rx = confirm_store().attach_waiter(&token)?;
    set_active_confirm_token(Some(token.clone()));
    open_sensitive_confirm_window(&app, &token)?;
    wait_for_confirm_decision(&app, rx, "profile creation declined").await?;
    let state = app.state::<ProfilesState>();
    let registry = state.snapshot();
    if let Some(profile) = find_profile(&registry, &profile_id) {
        return Ok(profile_view(profile, &registry));
    }
    let profile = state.pending_account.lock().unwrap().as_ref()
        .filter(|profile| profile.id == profile_id).cloned()
        .ok_or("profile was not created")?;
    let Some(switcher) = app.get_webview_window("profile-switcher") else {
        state.pending_account.lock().unwrap().take();
        return Err("profile creation cancelled".into());
    };
    if let Err(error) = create_terminal_window(&app, &profile_id, None, false, None, None, true, false) {
        state.pending_account.lock().unwrap().take();
        return Err(error);
    }
    let _ = switcher.close();
    Ok(profile_view(&profile, &registry))
}

/// Recompose every business window title from the registry (profile context)
/// and the renderer's cached label. Called after a metadata change and after
/// a window is created, because opening the second profile switches every
/// existing window into the profile-prefixed form. OAuth popups keep their
/// fixed sign-in title; switcher/native surfaces are not business windows.
fn refresh_window_titles(app: &tauri::AppHandle, registry: &ProfileRegistry) {
    let state = app.state::<ProfilesState>();
    for (label, window) in app.webview_windows() {
        let Some(binding) = state.binding(&label) else {
            continue;
        };
        let profile = find_profile(registry, &binding.profile_id);
        let renderer_title = state.renderer_title(&label).unwrap_or_default();
        let title = match binding.role {
            WindowRole::Terminal => {
                let base = compose_window_title(registry, profile, false, &renderer_title);
                if label.starts_with("terminal-agent-") && !base.starts_with("Osan — ") {
                    format!("Osan — {base}")
                } else {
                    base
                }
            }
            WindowRole::Admin => {
                compose_window_title(registry, profile, true, &renderer_title)
            }
            WindowRole::OAuth => continue,
        };
        if let Err(error) = window.set_title(&title) {
            tracing::warn!(window = %label, %error, "profile title update failed");
        }
    }
}

#[tauri::command]
fn profile_update(
    app: tauri::AppHandle,
    profile_id: String,
    name: Option<String>,
    color: Option<String>,
) -> Result<(), String> {
    let state = app.state::<ProfilesState>();
    state.mutate(|reg| {
        omtn_profiles::update_profile_metadata(reg, &profile_id, name.as_deref(), color.as_deref())
    })?;
    refresh_window_titles(&app, &state.snapshot());
    emit_to_window(&app, "main", "workspace-profiles-changed", serde_json::json!({}));
    Ok(())
}

#[tauri::command]
fn profile_set_default(app: tauri::AppHandle, profile_id: String) -> Result<(), String> {
    app.state::<ProfilesState>()
        .mutate(|reg| omtn_profiles::set_default_profile(reg, &profile_id))
}

#[tauri::command]
async fn profile_delete(app: tauri::AppHandle, profile_id: String) -> Result<(), String> {
    let state = app.state::<ProfilesState>();
    let registry = state.snapshot();
    let profile = find_profile(&registry, &profile_id)
        .ok_or_else(|| "profile not found".to_string())?;
    let (title, message) = if profile.direct_device.is_some() {
        ("nc_direct_delete_title", "nc_direct_delete_message")
    } else {
        ("nc_profile_delete_title", "nc_profile_delete_message")
    };
    let token = confirm_store().prepare_forced(
        omtn_confirm::ConfirmRequest {
            kind: "profile-delete".to_string(),
            title: title.to_string(),
            message: message.to_string(),
            fields: vec![
                omtn_confirm::ConfirmField {
                    label: "nc_profile_name".to_string(),
                    value: profile.name.clone(),
                    value_is_key: false,
                },
                omtn_confirm::ConfirmField {
                    label: "nc_server_current".to_string(),
                    value: if let Some(direct) = &profile.direct_device {
                        direct.address.to_string()
                    } else {
                        profile.web_base_url.clone()
                    },
                    value_is_key: false,
                },
            ],
        },
        serde_json::json!({ "profile_id": profile.id }),
    )?;
    let rx = confirm_store().attach_waiter(&token)?;
    set_active_confirm_token(Some(token.clone()));
    open_sensitive_confirm_window(&app, &token)?;
    wait_for_confirm_decision(&app, rx, "profile deletion declined").await
}

#[tauri::command]
async fn local_direct_device_add(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
    endpoint: omtn_profiles::DirectDevice,
) -> Result<ProfileView, String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") {
        return Err("local direct devices can only be added from a terminal window".into());
    }
    profile_create(app, name, None, Some(endpoint)).await
}

#[tauri::command]
async fn local_direct_device_probe(
    window: tauri::WebviewWindow,
    host: String,
) -> Result<Option<String>, String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") && label != "profile-switcher" {
        return Err("direct device probing is restricted to workspace windows".into());
    }
    Ok(omtn_direct::probe_direct_device_port(&host)
        .await?
        .map(|addr| addr.to_string()))
}

#[tauri::command]
async fn tailscale_probe_derp(
    window: tauri::WebviewWindow,
    spec: omt_common::models::DerpServerSpec,
) -> Result<omt_p2p::derp::DerpProbeResult, String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") && label != "profile-switcher" {
        return Err("DERP probing is restricted to workspace windows".into());
    }
    spec.validate()?;
    Ok(omt_p2p::derp::probe_derp_server(&spec).await)
}

#[tauri::command]
fn tailscale_parse_derp_map(
    window: tauri::WebviewWindow,
    raw: String,
) -> Result<Vec<omt_common::models::DerpServerSpec>, String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") && label != "profile-switcher" {
        return Err("DERP map parsing is restricted to workspace windows".into());
    }
    if raw.len() > 256 * 1024 {
        return Err("derpMap JSON exceeds 256 KiB limit".into());
    }
    omt_common::models::parse_tailscale_derp_map(&raw)
}

#[tauri::command]
async fn tailscale_local_peers(
    window: tauri::WebviewWindow,
) -> Result<Vec<omt_p2p::tailscale::LocalTailscalePeer>, String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") && label != "profile-switcher" {
        return Err("Tailscale peer discovery is restricted to workspace windows".into());
    }
    Ok(omt_p2p::tailscale::discover_local_tailscale_peers().await)
}

#[tauri::command]
async fn local_direct_device_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    id: String,
) -> Result<(), String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") {
        return Err("local direct devices can only be removed from a terminal window".into());
    }
    let registry = app.state::<ProfilesState>().snapshot();
    let profile = find_profile(&registry, &id)
        .ok_or_else(|| "direct device not found".to_string())?;
    if profile.direct_device.is_none() {
        return Err("only direct devices can be removed from the device list".into());
    }
    profile_delete(app, id).await
}

#[tauri::command]
async fn local_direct_device_update(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    id: String,
    expected: omtn_profiles::DirectDevice,
    endpoint: omtn_profiles::DirectDevice,
) -> Result<(), String> {
    let label = window.label();
    if label != "main" && !label.starts_with("terminal-") {
        return Err("local direct devices can only be updated from a terminal window".into());
    }
    let state = app.state::<ProfilesState>();
    let registry = state.snapshot();
    let profile = find_profile(&registry, &id)
        .ok_or_else(|| "direct device not found".to_string())?;
    if profile.direct_device.is_none() {
        return Err("only direct devices can be updated from the device list".into());
    }
    omtn_profiles::validate_direct_device_update(&registry, &id, &expected, &endpoint)?;
    let token = confirm_store().prepare_forced(
        omtn_confirm::ConfirmRequest {
            kind: "local-omtc-setup".to_string(),
            title: "nc_direct_update_title".to_string(),
            message: "nc_direct_update_message".to_string(),
            fields: direct_device_update_fields(&profile.name, &expected, &endpoint),
        },
        serde_json::json!({
            "profile_id": &profile.id,
            "expected": &expected,
            "endpoint": &endpoint,
        }),
    )?;
    let rx = confirm_store().attach_waiter(&token)?;
    set_active_confirm_token(Some(token.clone()));
    open_sensitive_confirm_window(&app, &token)?;
    wait_for_confirm_decision(&app, rx, "direct device update declined").await?;
    state.mutate(|reg| {
        omtn_profiles::update_direct_device(reg, &id, &expected, endpoint)
    })?;
    for (label, _) in app.webview_windows() {
        if is_terminal_window(&label) || label == "profile-switcher" {
            emit_to_window(&app, &label, "workspace-profiles-changed", serde_json::json!({}));
        }
    }
    Ok(())
}

/// Business-page entry: it can only ask for the trusted switcher surface; it
/// never learns another profile's URL or state.
#[tauri::command]
async fn open_profile_switcher(app: tauri::AppHandle, start_with: Option<String>) -> Result<(), String> {
    show_profile_picker(&app, false, start_with.as_deref())
}

fn show_profile_picker(app: &tauri::AppHandle, admin: bool, start_with: Option<&str>) -> Result<(), String> {
    let (label, title, store) = if admin {
        ("profile-admin-picker", "Admin — Select account", "_admin_picker")
    } else {
        ("profile-switcher", "Accounts — Oh My Term", "_switcher")
    };
    let synced_theme = match LAST_THEME_DARK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some("dark"),
        2 => Some("light"),
        _ => None,
    };
    if let Some(existing) = app.get_webview_window(label) {
        if let Some(theme) = synced_theme {
            let _ = existing.set_theme(Some(if theme == "dark" {
                tauri::Theme::Dark
            } else {
                tauri::Theme::Light
            }));
            let _ = existing.eval(format!(
                "try{{localStorage.setItem('theme',{});window.__omtTheme&&window.__omtTheme.apply();}}catch(_){{}}",
                serde_json::json!(theme)
            ));
        }
        let _ = existing.show();
        let _ = existing.set_focus();
        if let Some(mode @ ("device" | "local" | "account")) = start_with {
            emit_to_window(app, label, "omt-device-add-mode", serde_json::json!({ "mode": mode }));
        }
        return Ok(());
    }
    let mut init_script = desktop_shell_init_script(None);
    if let Some(theme) = synced_theme {
        init_script.push_str(&format!(
            "\ntry{{localStorage.setItem('theme',{});}}catch(_){{}}",
            serde_json::json!(theme)
        ));
    }
    if admin {
        init_script.push_str("\nwindow.__omtPickAdminProfile = true;");
    }
    if let Some(mode @ ("device" | "local" | "account")) = start_with {
        init_script.push_str(&format!("\nwindow.__omtDeviceAddMode = {};", serde_json::json!(mode)));
    }
    let (native_theme, bg_color) = initial_window_theme_and_bg();
    let mut wb = tauri::WebviewWindowBuilder::new(
        app,
        label,
        tauri::WebviewUrl::App("profile-switcher.html".into()),
    )
    .title(title)
    .background_color(bg_color)
    .theme(Some(native_theme))
    .visible(false)
    // Tauri's native drop handler broadcasts file paths to every WebView
    // that listens for the same event name; the pages never use it.
    .disable_drag_drop_handler()
    .inner_size(520.0, 620.0)
    .min_inner_size(420.0, 480.0)
    .on_document_title_changed(|window, title| {
        if !title.trim().is_empty() {
            let _ = window.set_title(&title);
        }
    })
    .on_page_load(|window, payload| {
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            let _ = window.show();
            let _ = window.set_focus();
        }
    })
    .initialization_script(init_script)
    .on_navigation(|nav_url| {
        if !allows_local_app_navigation(nav_url) {
            tracing::warn!("profile-switcher blocked navigation to: {nav_url}");
            return false;
        }
        true
    });
    // The switcher must not share the legacy business partition: it is a
    // native trust surface and owns no omta state.
    wb = wb.data_directory(native_surface_data_dir(app, store)?);
    #[cfg(target_os = "macos")]
    {
        // The switcher owns no business state, but still gets its own store
        // so its localStorage cannot ride the default profile's partition.
        wb = wb.data_store_identifier(profile_data_store_identifier(store));
    }
    let proxy_args = crate::proxy_config::webview_browser_args(); // #3 §0a-5
    if !proxy_args.is_empty() {
        wb = wb.additional_browser_args(&proxy_args);
    }
    let window = wb.build().map_err(|e| e.to_string())?;
    configure_windows_webview(&window);
    schedule_popup_reveal_fallback(window);
    Ok(())
}

#[cfg(test)]
fn onboarding_app_path(cdp_port: Option<u16>) -> String {
    if cdp_port.is_some() {
        "onboarding.html?cdp=1".to_string()
    } else {
        "onboarding.html".to_string()
    }
}

fn onboarding_app_url() -> &'static str {
    if cfg!(windows) {
        "http://tauri.localhost/onboarding.html"
    } else {
        "tauri://localhost/onboarding.html"
    }
}

fn admin_app_url() -> &'static str {
    if cfg!(windows) {
        "http://tauri.localhost/admin.html"
    } else {
        "tauri://localhost/admin.html"
    }
}

/// Issue #182: the main, admin, terminal, and sensitive-confirm windows must
/// never navigate off the app origin. Everything they legitimately show is
/// local bundled content (the omta loader swaps it via document.write, which
/// is not a navigation), so a cross-origin navigation means injected page JS
/// or a bug — block it. Without this guard any navigation turns the window
/// into a remote page that still carries the invoke bridge. The OAuth popup
/// is the one deliberate exception and keeps its own stricter guard
/// (`oauth_navigation_action`).
pub(crate) fn allows_local_app_navigation(nav_url: &url::Url) -> bool {
    // Allow `about:srcdoc` for the isolated Osan sandbox `<iframe srcdoc>` on
    // WKWebView (macOS): WKWebView routes srcdoc subframe loads through
    // decidePolicyForNavigationAction, and blocking it broke `js_run`.
    // `about:srcdoc` cannot load remote origins and stays bound by the page's
    // Trusted Types + SHA-256 CSP + `sandbox="allow-scripts"` opaque origin.
    if matches!(nav_url.as_str(), "about:blank" | "about:srcdoc") {
        return true;
    }
    let scheme = nav_url.scheme();
    let host = nav_url.host_str().unwrap_or("");
    if cfg!(windows) {
        scheme == "http" && host == "tauri.localhost"
    } else {
        scheme == "tauri" && host == "localhost"
    }
}

/// The onboarding entry URL with `?edit=1`, which makes onboarding.html show
/// the connection form pre-filled with the cached omts URL and stay there
/// instead of re-opening the terminal. Used by the tray "Change omts URL" item
/// and the `omtn_reconfigure` command (the omta "modify connection" entry).
fn onboarding_edit_app_url() -> String {
    format!("{}?edit=1", onboarding_app_url())
}

fn cdp_browser_args(port: u16) -> String {
    format!("--remote-debugging-port={port}")
}

/// CDP (--remote-debugging-port) profile directory (issue #178 R11).
///
/// The directory name is predictable, so it must not blindly land in a
/// shared parent: another local user could pre-create it to capture or seed
/// the browser profile. Unix: prefer the per-user `$XDG_RUNTIME_DIR`; fall
/// back to the system temp dir only after an ownership check on an existing
/// directory, and create fresh directories 0700.
fn cdp_data_directory(port: u16) -> Result<std::path::PathBuf, String> {
    let name = format!("omtn-desktop-cdp-{port}");
    #[cfg(unix)]
    {
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
            let base = std::path::PathBuf::from(xdg);
            if base.is_dir() && dir_is_writable(&base) {
                return ensure_cdp_data_directory_as(&base.join(&name), current_uid());
            }
        }
        ensure_cdp_data_directory_as(&std::env::temp_dir().join(name), current_uid())
    }
    #[cfg(not(unix))]
    {
        // Windows: %TEMP% is already per-user and ACL-scoped by the OS, so
        // the Unix ownership check has no equivalent here — keep the
        // previous behavior and let WebView2 create the directory with
        // inherited ACLs.
        Ok(std::env::temp_dir().join(name))
    }
}

/// Does this directory accept writes? Probe-creates a throwaway file.
#[cfg(unix)]
fn dir_is_writable(dir: &std::path::Path) -> bool {
    use std::io::Write as _;
    let probe = dir.join(".omtn-desktop-cdp-probe");
    let ok = std::fs::File::create(&probe)
        .and_then(|mut f| f.write_all(b""))
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe { libc::getuid() as u32 }
}

/// Validate / create the CDP profile directory. An existing directory must be
/// owned by the current uid; fresh directories are created 0700. A create
/// race (someone makes it between the stat and the mkdir) fails the create
/// and refuses startup — fail-closed either way.
#[cfg(unix)]
fn ensure_cdp_data_directory_as(
    path: &std::path::Path,
    current_uid: u32,
) -> Result<std::path::PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            if meta.uid() != current_uid {
                return Err(format!(
                    "refusing to start with --cdp-port: {} exists and is owned by \
                     uid {} (current uid {}) — another local user could have \
                     pre-created it to capture the CDP browser profile; remove \
                     the directory or point XDG_RUNTIME_DIR at a per-user runtime dir",
                    path.display(),
                    meta.uid(),
                    current_uid
                ));
            }
            Ok(path.to_path_buf())
        }
        Ok(_) => Err(format!(
            "refusing to start with --cdp-port: {} exists and is not a directory",
            path.display()
        )),
        Err(_) => {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|e| format!("cannot create CDP data directory {}: {e}", path.display()))?;
            Ok(path.to_path_buf())
        }
    }
}

fn validate_external_url(url: &str) -> Result<url::Url, String> {
    let parsed: url::Url = url.parse().map_err(|e: url::ParseError| e.to_string())?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err("external URL must use http:// or https://".to_string());
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainWindowCloseBehavior {
    HideToTray,
    ExitApp,
}

fn main_window_close_behavior() -> MainWindowCloseBehavior {
    // Windows AND macOS: the tray owns "Quit", so closing the last terminal
    // window keeps the app alive — the tray menu stays reachable and on macOS
    // a Dock click reopens the window (RunEvent::Reopen). Linux keeps the
    // old exit-on-close behavior (no tray there today).
    if cfg!(windows) || cfg!(target_os = "macos") {
        MainWindowCloseBehavior::HideToTray
    } else {
        MainWindowCloseBehavior::ExitApp
    }
}

/// Terminal windows: the primary "main" window plus every additional window
/// opened by `open_terminal_window` (labels "terminal-N"). Auxiliary windows
/// (admin / oauth / sensitive-confirm) are not terminal windows.
fn is_terminal_window(label: &str) -> bool {
    label == "main" || label.starts_with("terminal-")
}

/// Tray/Dock/hotkey target (issue #18 §5.2): the terminal window the user
/// last focused, else the primary, else any live terminal — never a hardcoded
/// "main" that may belong to another profile or not exist at all.
fn focused_terminal_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    let windows = app.webview_windows();
    windows
        .iter()
        .find(|(label, window)| {
            is_terminal_window(label) && window.is_focused().unwrap_or(false)
        })
        .map(|(_, window)| window.clone())
        .or_else(|| windows.get("main").cloned())
        .or_else(|| {
            windows
                .iter()
                .find(|(label, _)| is_terminal_window(label))
                .map(|(_, window)| window.clone())
        })
}

/// Close policy for terminal windows. While other terminal windows are live,
/// closing one is a plain close — only the LAST terminal window gets the
/// main-window semantics (hide to tray on Windows, exit the app elsewhere).
/// Without this, exiting on the first close would kill the other windows.
fn window_close_behavior(
    window_label: &str,
    other_terminal_windows_live: bool,
) -> Option<MainWindowCloseBehavior> {
    if !is_terminal_window(window_label) {
        return None;
    }
    (!other_terminal_windows_live).then(main_window_close_behavior)
}

fn tray_enabled() -> bool {
    matches!(
        main_window_close_behavior(),
        MainWindowCloseBehavior::HideToTray
    )
}

/// Title disambiguation for multi-profile installs (issue #18 §5.2): once two
/// or more profiles exist, every business window names its profile (colour is
/// only an aid, never the sole signal). A single-profile install keeps the
/// historical title.
fn profile_window_title(registry: &ProfileRegistry, profile: Option<&Profile>, admin: bool) -> String {
    if let (true, Some(profile)) = (profile_context_visible(registry, profile), profile) {
        return contextual_window_title(profile, "omt", admin);
    }
    if admin {
        "Admin — Oh My Term".to_string()
    } else {
        "Oh My Term".to_string()
    }
}

/// Whether titles must carry the profile context at all.
fn profile_context_visible(registry: &ProfileRegistry, profile: Option<&Profile>) -> bool {
    profile.is_some() && omtn_profiles::active_profiles(registry).len() >= 2
}

/// Renderer titles that say nothing beyond "this is the app" (the page's
/// static <title>, or the admin chrome). They must not be appended to the
/// profile prefix.
fn is_generic_window_title(title: &str) -> bool {
    matches!(
        title.trim().to_lowercase().as_str(),
        ""
            | "oh my term"
            | "oh my term - terminal"
            | "oh my term - admin"
            | "admin — oh my term"
            | "oh my term — admin"
            | "oh my term — setup"
            | "oh my term - trusted user devices"
    )
}

/// Multi-profile title: `<session> [<device>] - <profile>` so the window is
/// identifiable before the profile name is even read. The session label comes
/// from the page (active session name, `omt` when the page has no label yet).
fn contextual_window_title(profile: &Profile, label: &str, admin: bool) -> String {
    format!(
        "{label} [{}] - {}{}",
        profile_short_host(profile),
        profile.name,
        if admin { " (Admin)" } else { "" }
    )
}

/// Final window title = the renderer's own label (the active session name the
/// terminal page puts in document.title) + the native profile context. The
/// renderer pushes its label through `shell_set_window_title`, so the native
/// side must rebuild — not blindly replace — the title: replacing dropped
/// the profile name as soon as a session labelled itself.
fn compose_window_title(
    registry: &ProfileRegistry,
    profile: Option<&Profile>,
    admin: bool,
    renderer_title: &str,
) -> String {
    let renderer = renderer_title.trim();
    if !profile_context_visible(registry, profile) {
        let contextual = profile_window_title(registry, profile, admin);
        if is_generic_window_title(renderer) {
            return contextual;
        }
        return renderer.to_string();
    }
    let Some(profile) = profile else {
        return profile_window_title(registry, profile, admin);
    };
    let label = if is_generic_window_title(renderer) {
        "omt"
    } else {
        renderer
    };
    contextual_window_title(profile, label, admin)
}

/// The most distinguishing label of a server host: the first DNS label
/// (`gpu.x.example.com` → `gpu`, `sg.example.com` → `sg`). IP literals and
/// single-label hosts are shown whole so the title never loses information.
fn profile_short_host(profile: &Profile) -> String {
    let host = shell_profile_info(profile).host;
    let base = host.split(':').next().unwrap_or(host.as_str());
    if base.parse::<std::net::IpAddr>().is_ok() || !base.contains('.') {
        return base.to_string();
    }
    base.split('.')
        .next()
        .filter(|label| !label.is_empty())
        .unwrap_or(base)
        .to_string()
}

fn normalize_window_title(title: &str) -> &str {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        "Oh My Term"
    } else {
        trimmed
    }
}

fn terminal_app_path(cdp_port: Option<u16>) -> String {
    if cdp_port.is_some() {
        "terminal.html?cdp=1".to_string()
    } else {
        "terminal.html".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    mod pin_shape_under_test {
        include!("../pin_shape.rs");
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
        // 43 chars without padding — wrong length, not a canonical form.
        assert!(check("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA").is_some());
        // 44 chars but no '=' at the end (e.g. a 33-byte value).
        assert!(check("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVAB").is_some());
        // Padding in the middle / non-base64 chars.
        assert!(check("APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBo!A=").is_some());
        // Whitespace damage from copy-paste.
        assert!(check(" APPxlwaue+tP9oDm9pgsqKGYSKHRsaS3VNoN8ZyBoVA=").is_some());
        assert!(check("").is_some());
    }

    /// Issue #182: the app ACL only takes effect once permissions/omta.toml
    /// Issue #2: every entry serve must pass through the CSP connect-src
    /// pinning choke point — an XSS in the served page may otherwise
    /// exfiltrate over fetch/XHR/WS to arbitrary origins (the static policy
    /// keeps the https:/wss: wildcards before origin pinning). This pins the WIRING;
    /// the rewrite itself has its own unit tests in omtn_shell.rs, and the
    /// static policy shape is pinned by scripts/check-csp-policy.py.
    #[test]
    fn omta_load_entry_pins_csp_connect_src() {
        let source = include_str!("main.rs");
        // The anchor is assembled at runtime so this test's own source never
        // contains the literal — split().nth(1) then lands on the real
        // function body, cut at the next top-level fn.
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
                .any(|line| line.contains("omtn_shell::pin_entry_csp_connect_src(&html")),
            "omta_load_entry must call omtn_shell::pin_entry_csp_connect_src on \
             the served HTML and use the result — removing the call reopens \
             the XSS exfiltration channel tracked in issue #2"
        );
    }

    /// issue #16 (codex round 2): the confirmation / SSH-credentials pages
    /// must be decided BEFORE the loader touches the activated omta — an
    /// older active bundle's copy of the confirm page approves kinds it
    /// cannot even display. Same source-level technique as the CSP pin test.
    #[test]
    fn omta_load_entry_serves_shell_owned_pages_from_the_build() {
        let source = include_str!("main.rs");
        let anchor = ["fn ", "omta_load_", "entry("].concat();
        let body = source
            .split(anchor.as_str())
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("omta_load_entry should be defined");
        let code_lines: Vec<&str> = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        let at = |needle: &str| {
            code_lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("omta_load_entry lost `{needle}`"))
        };
        let branch = at("if omtn_shell::is_shell_owned_entry(&entry) {");
        // The shell-owned branch exits with the embedded page before any
        // OTA loading, readiness record or API-origin rewriting.
        let embedded = at("return Ok(fallback.to_string());");
        assert_eq!(embedded, branch + 1);
        assert!(embedded < at("let load = runtime.begin_omta_load(&reporter);"));
        assert!(embedded < at("omtn_shell::read_active_entry(&app_data_dir, &entry)"));
        assert!(embedded < at("omtn_shell::audit_served_entry("));
        assert!(embedded < at("omtn_shell::pin_entry_csp_connect_src(&html"));
    }

    /// exists, and then every registered command must appear in some
    /// permission set — a command missing from the file fails at runtime
    /// with "not allowed by ACL" instead of compile time. This test pins
    /// permissions ⊇ generate_handler so adding a command without a
    /// permission entry breaks the build gate.
    #[test]
    fn acl_permissions_cover_all_registered_commands() {
        let source = include_str!("main.rs");
        let identity = include_str!("identity.rs");
        let ws_proxy_src = include_str!("ws_proxy.rs");
        // rsplit: the string literal above also contains the anchor, and the
        // real registration sits later in the file than this test.
        let registry = source
            .rsplit("tauri::generate_handler![")
            .next()
            .and_then(|tail| tail.split("])").next())
            .expect("generate_handler block should be present");
        let registered: Vec<String> = registry
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("#[") && !line.is_empty())
            .filter_map(|line| line.trim_end_matches(',').rsplit("::").next())
            .map(str::to_string)
            .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .collect();
        assert!(
            registered.len() >= 50,
            "expected the full command registry, parsed only {registered:?}"
        );

        assert!(registered.iter().any(|cmd| cmd == "local_direct_device_update"));
        let mut allowed: Vec<String> = Vec::new();
        for file in [include_str!("../permissions/omta.toml")] {
            for line in file.lines() {
                let line = line.trim();
                if let Some(item) = line
                    .strip_prefix("\"")
                    .and_then(|rest| rest.strip_suffix("\","))
                {
                    allowed.push(item.to_string());
                }
            }
        }
        for cmd in &registered {
            assert!(
                allowed.contains(cmd),
                "command `{cmd}` is registered in generate_handler! but absent from \
                 permissions/omta.toml — remote-origin ACL stays closed, but the \
                 bundled omta would get \"not allowed by ACL\" at runtime"
            );
        }
        // The sensitive-confirm window must stay minimal (issue #128): loader
        // entry plus its two commands and nothing else.
        let confirm_block: Vec<&str> = include_str!("../permissions/omta.toml")
            .lines()
            .skip_while(|l| !l.contains("identifier = \"allow-sensitive-confirm\""))
            .skip(1)
            .take_while(|l| !l.trim_start().starts_with("[["))
            .map(str::trim)
            .filter_map(|l| l.strip_prefix("\"").and_then(|r| r.strip_suffix("\",")))
            .collect();
        assert_eq!(
            confirm_block,
            vec![
                "omta_load_entry",
                "native_confirm_lookup",
                "native_confirm_resolve"
            ],
            "sensitive-confirm permission set must stay minimal"
        );

        // The agent command family (agent-harness contract §5 ACL) lives in
        // its OWN permission identifier, and its capability window set must
        // exclude the admin window — admin shares origin and credentials
        // with main and must not reach agent secrets/http.
        let permission_items = |identifier: &str| -> Vec<String> {
            include_str!("../permissions/omta.toml")
                .lines()
                .skip_while(|l| !l.contains(&format!("identifier = \"{identifier}\"")))
                .skip(1)
                .take_while(|l| !l.trim_start().starts_with("[["))
                .map(str::trim)
                .filter_map(|l| l.strip_prefix("\"").and_then(|r| r.strip_suffix("\",")))
                .map(str::to_string)
                .collect()
        };
        assert_eq!(
            permission_items("allow-agent"),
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
                "agent_local_bash",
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
        let shell_items = permission_items("allow-omta-shell");
        for cmd in permission_items("allow-agent") {
            assert!(
                !shell_items.contains(&cmd),
                "the admin-including shell set must not grant {cmd}"
            );
        }
        // Confirm resolution belongs to the sensitive-confirm window alone:
        // a compromised main/admin window must not be able to approve a
        // pending gated change itself (win-test real-device finding).
        for cmd in ["native_confirm_lookup", "native_confirm_resolve"] {
            assert!(
                !shell_items.iter().any(|c| c == cmd),
                "the shell set must not grant {cmd} — confirm window only"
            );
        }
        let agent_capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/agent.json"))
                .expect("capabilities/agent.json parses");
        let windows: Vec<String> = agent_capability["windows"]
            .as_array()
            .expect("agent capability windows array")
            .iter()
            .map(|w| w.as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(windows, vec!["main".to_string(), "terminal-*".to_string()]);
        assert!(
            !windows.iter().any(|w| w == "admin"),
            "the agent capability must exclude the admin window"
        );
        // Embedded page-* child webviews may ONLY reach the passive
        // nonce-validated `page_session_report` bridge, never omta-shell,
        // agent, or page-sessions management commands.
        assert_eq!(
            permission_items("allow-page-bridge"),
            vec!["page_session_report".to_string()],
            "allow-page-bridge must stay strictly report-only"
        );
        let page_bridge_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/page-bridge.json"))
                .expect("capabilities/page-bridge.json parses");
        assert_eq!(
            page_bridge_cap["permissions"],
            serde_json::json!(["allow-page-bridge"])
        );
        assert_eq!(
            page_bridge_cap["webviews"],
            serde_json::json!(["page-*"])
        );
        let page_sessions_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/page-sessions.json"))
                .expect("capabilities/page-sessions.json parses");
        assert_eq!(
            page_sessions_cap["windows"],
            serde_json::json!(["main", "terminal-*"])
        );
        assert!(identity.contains("#[tauri::command]"));
        assert!(ws_proxy_src.contains("#[tauri::command]"));
    }

    #[test]
    fn cdp_browser_args_uses_requested_port() {
        assert_eq!(cdp_browser_args(9333), "--remote-debugging-port=9333");
    }

    #[test]
    fn cdp_data_directory_is_isolated_per_port() {
        // Unix: route through a private XDG_RUNTIME_DIR so the test neither
        // litters the system temp dir nor depends on the host's XDG state.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let xdg = tempfile::tempdir().unwrap();
            temp_env::with_var("XDG_RUNTIME_DIR", Some(xdg.path()), || {
                let dir = cdp_data_directory(9333).unwrap();
                assert!(dir.starts_with(xdg.path()));
                assert!(dir.to_string_lossy().contains("omtn-desktop-cdp-9333"));
                assert!(dir.is_dir());
                assert_eq!(
                    std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            });
        }
        #[cfg(not(unix))]
        {
            let dir = cdp_data_directory(9333).unwrap();
            assert!(dir.to_string_lossy().contains("omtn-desktop-cdp-9333"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn cdp_data_directory_falls_back_to_temp_when_xdg_is_unusable() {
        // Missing XDG_RUNTIME_DIR and a bogus path both fall back to the
        // system temp dir (still ownership-checked + 0700).
        for xdg in [None, Some("/nonexistent-omtn-cdp-test")] {
            temp_env::with_var("XDG_RUNTIME_DIR", xdg, || {
                let dir = cdp_data_directory(39011).unwrap();
                assert!(dir.starts_with(std::env::temp_dir()));
                let _ = std::fs::remove_dir(&dir);
            });
        }
    }

    #[cfg(unix)]
    #[test]
    fn cdp_data_directory_rejects_a_foreign_owned_directory() {
        use std::os::unix::fs::MetadataExt;
        let base = tempfile::tempdir().unwrap();
        let target = base.path().join("omtn-desktop-cdp-foreign");
        std::fs::create_dir(&target).unwrap();
        let owner = std::fs::metadata(&target).unwrap().uid();
        assert!(ensure_cdp_data_directory_as(&target, owner).is_ok());
        let err = ensure_cdp_data_directory_as(&target, owner + 1).unwrap_err();
        assert!(err.contains("owned by uid"), "unexpected: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn cdp_data_directory_rejects_an_existing_non_directory() {
        let base = tempfile::tempdir().unwrap();
        let target = base.path().join("omtn-desktop-cdp-file");
        std::fs::write(&target, b"x").unwrap();
        let err = ensure_cdp_data_directory_as(&target, current_uid()).unwrap_err();
        assert!(err.contains("not a directory"), "unexpected: {err}");
    }

    #[test]
    fn terminal_app_path_enables_cdp_api_when_debug_port_is_requested() {
        assert_eq!(terminal_app_path(None), "terminal.html");
        assert_eq!(terminal_app_path(Some(9333)), "terminal.html?cdp=1");
    }

    #[test]
    fn onboarding_app_path_is_local_onboarding_page() {
        assert_eq!(onboarding_app_path(None), "onboarding.html");
        assert_eq!(onboarding_app_path(Some(9333)), "onboarding.html?cdp=1");
    }

    #[test]
    fn onboarding_app_url_uses_platform_local_app_origin() {
        if cfg!(windows) {
            assert_eq!(
                onboarding_app_url(),
                "http://tauri.localhost/onboarding.html"
            );
        } else {
            assert_eq!(onboarding_app_url(), "tauri://localhost/onboarding.html");
        }
    }

    /// Issue #182: the navigation guard admits the platform's local app
    /// origin and about:blank, and nothing else — a remote page in one of
    /// these windows still carries the invoke bridge.
    #[test]
    fn local_navigation_guard_admits_only_app_origin() {
        let local = if cfg!(windows) {
            "http://tauri.localhost/terminal.html"
        } else {
            "tauri://localhost/terminal.html"
        };
        assert!(allows_local_app_navigation(&local.parse().unwrap()));
        assert!(allows_local_app_navigation(&"about:blank".parse().unwrap()));
        assert!(allows_local_app_navigation(&"about:srcdoc".parse().unwrap()));
        for remote in [
            "https://attacker.example/auth",
            "http://tauri.localhost.evil.com/",
            "http://localhost:8080/",
            "file:///etc/passwd",
            "about:config",
        ] {
            let url: url::Url = remote.parse().unwrap();
            assert!(
                !allows_local_app_navigation(&url),
                "guard must block {remote}"
            );
        }
        // Windows uses an http origin; the tauri scheme must not pass there,
        // and vice versa on other platforms.
        let other = if cfg!(windows) {
            "tauri://localhost/x"
        } else {
            "http://tauri.localhost/x"
        };
        assert!(!allows_local_app_navigation(&other.parse().unwrap()));
    }

    #[test]
    fn onboarding_edit_app_url_appends_edit_query_and_parses() {
        let url = onboarding_edit_app_url();
        assert!(url.ends_with("?edit=1"), "got {url}");
        url::Url::parse(&url).expect("onboarding edit url parses");
    }

    #[test]
    fn normalize_window_title_falls_back_to_app_name() {
        assert_eq!(normalize_window_title(""), "Oh My Term");
        assert_eq!(normalize_window_title("   "), "Oh My Term");
        assert_eq!(
            normalize_window_title("build shell [Alpha]"),
            "build shell [Alpha]"
        );
    }

    #[test]
    fn validate_external_url_rejects_non_http_schemes() {
        assert!(validate_external_url("https://example.com").is_ok());
        assert!(validate_external_url("http://example.com").is_ok());
        let err = validate_external_url("javascript:alert(1)").expect_err("must reject");
        assert!(err.contains("http:// or https://"), "unexpected err: {err}");
        validate_external_url("file:///etc/passwd").expect_err("file must reject");
        validate_external_url("mailto:a@b.c").expect_err("mailto must reject");
    }

    /// issue #16 W5-06 (r2): the plugin's IPC surface is GONE, so the old
    /// "same allowlist on both sides" test is moot — no capability may grant
    /// the page ANY shell-plugin permission (`shell:default` = `allow-open`
    /// alone; execute/spawn would be a process-launch primitive), the
    /// config must not re-arm the plugin's regex gate, and tauri.conf.json
    /// must not carry inline capabilities that do. The enumeration reads the
    /// capabilities DIRECTORY at test time (a sixth capability file added
    /// later is covered automatically — the hand-written list of five was
    /// the review's follow-up finding), plus the inline
    /// `app.security.capabilities` form.
    #[test]
    fn no_capability_grants_the_shell_plugin_to_any_page() {
        let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
        let capabilities_dir = manifest_dir.join("capabilities");
        let mut checked = Vec::new();
        let entries = std::fs::read_dir(&capabilities_dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", capabilities_dir.display()));
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let file = path.file_name().unwrap().to_string_lossy().to_string();
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let cap: serde_json::Value = serde_json::from_str(&source)
                .unwrap_or_else(|e| panic!("{file} parses: {e}"));
            for perm in cap["permissions"].as_array().unwrap_or_else(|| panic!("{file} permissions")) {
                let name = perm.as_str().unwrap_or_else(|| panic!("{file}: {perm}"));
                assert!(
                    !name.starts_with("shell:"),
                    "{file}: the page must not hold the shell plugin permission {name}"
                );
            }
            checked.push(file);
        }
        assert!(
            checked.len() >= 5,
            "the capability enumeration must actually cover the directory: {checked:?}"
        );
        // The regex gate on the plugin's IPC is not coming back either, and
        // no inline capability grants shell permissions behind our backs.
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .expect("tauri.conf.json parses");
        assert!(
            conf.pointer("/plugins/shell").is_none(),
            "the shell plugin must not be re-armed in tauri.conf.json"
        );
        for inline in conf
            .pointer("/app/security/capabilities")
            .and_then(|c| c.as_array())
            .into_iter()
            .flatten()
        {
            for perm in inline["permissions"].as_array().unwrap_or(&Vec::new()) {
                let name = perm.as_str().unwrap_or_default();
                assert!(
                    !name.starts_with("shell:"),
                    "inline capability {:?} grants the shell plugin {name}",
                    inline["identifier"]
                );
            }
        }
    }

    /// issue #16 W5-06 (r2/r3): with the plugin IPC gone, the injected
    /// takeover script IS the external-link path: capture-phase (ahead of
    /// the plugin's dead body listener), only for `target=_blank` anchors
    /// whose href starts with http/https, preventDefault + stopPropagation,
    /// then the native `open_external_url` — which owns the parse and the
    /// allowlist. The loader's document rewrite clears every listener and
    /// re-runs this script — so the second pass must RE-REGISTER the click
    /// listener (r2's `__omtExternalLinkTakeover` early return kept the
    /// window marker but stranded the listener: after the rewrite a normal
    /// HTTPS `_blank` click only reached the revoked plugin entry). The
    /// per-event marker keeps one click at one open even if registration
    /// ever happens twice on one document.
    #[test]
    fn the_init_script_takes_blank_http_anchors_to_the_native_opener() {
        let script = external_link_takeover_script();
        // The takeover must actually be INJECTED with the init script (the
        // loader's rewrite re-runs it; the page-side behavior tests evaluate
        // the text directly and would not notice a missing injection). The
        // BEHAVIOR — which anchors are taken over, prevent → stop → exactly
        // one native open, re-registration after the loader rewrite — is
        // pinned by the lane's vitest suite
        // (omtn_external_link_takeover.test.js, real-loader-rewrite case)
        // and the r3-f WebKitGTK rig, so the per-shape literal checks that
        // used to live here are gone; these pins hold only the wiring.
        let injected = desktop_shell_init_script(None);
        assert!(
            injected.contains("window.addEventListener('click'"),
            "the init script must carry the external-link takeover"
        );
        assert!(
            injected.contains("invoke('open_external_url', { url: href })"),
            "the injected takeover must route through the native opener"
        );
        // The page never reaches the plugin's IPC from our script.
        assert!(!script.contains("plugin:shell|open"));
    }

    /// issue #16 W5-06 (r2): `open_external_url` is the single gate — the
    /// review's split samples must behave on the ONE remaining surface the
    /// way the native parser always did: case- and special-scheme variants
    /// are accepted and normalized, parser-invalid input is refused.
    #[test]
    fn open_external_url_matrix_covers_the_review_samples() {
        // Accepted and NORMALIZED (the shell opens the canonical form).
        assert_eq!(
            validate_external_url("HTTPS://example.test/").unwrap().as_str(),
            "https://example.test/"
        );
        assert_eq!(
            validate_external_url("http:example.test").unwrap().as_str(),
            "http://example.test/"
        );
        // Refused: the inputs ONLY the old plugin regex would have let
        // through.
        for bad in ["https://[bad", "https://%zz/", "https://host:bad/"] {
            assert!(
                validate_external_url(bad).is_err(),
                "{bad} must be refused"
            );
        }
        // And the families both gates always refused stay refused.
        for bad in ["mailto:a@b.c", "tel:+15551234567", "javascript:alert(1)", "https://"] {
            assert!(validate_external_url(bad).is_err(), "{bad} must be refused");
        }
    }

    fn temp_config_store(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "omtn-desktop-config-{tag}-{}.json",
            std::process::id()
        ))
    }

    #[cfg(unix)]
    fn file_mode(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
            .permissions()
            .mode()
            & 0o777
    }

    /// issue #16 W9-04: desktop.json holds the server root, the update
    /// channel and the key registry — and, before this fix, the proxy
    /// password. The temp file's mode becomes the config's mode through the
    /// rename, so it must be created owner-only regardless of the umask.
    #[cfg(unix)]
    #[test]
    fn desktop_config_is_written_owner_only() {
        let store = temp_config_store("mode");
        let _ = std::fs::remove_file(&store);
        write_config_at(
            Some(&store),
            &serde_json::json!({"web_base_url": "https://a.test/"}),
        )
        .unwrap();
        assert_eq!(file_mode(&store), 0o600, "desktop.json must be owner-only");
        let _ = std::fs::remove_file(&store);
    }

    /// issue #16 W9-04: what a machine upgraded from an older shell has — a
    /// world-readable desktop.json whose proxy URL still carries its
    /// credentials. One startup makes the file owner-only, takes the
    /// credentials out of it (keeping every other key) and still
    /// authenticates for this run; the page never sees the password.
    #[cfg(unix)]
    #[test]
    fn startup_hardening_tightens_the_file_and_moves_proxy_credentials_out() {
        use std::os::unix::fs::PermissionsExt;
        let store = temp_config_store("harden");
        let _ = std::fs::remove_file(&store);
        std::fs::write(
            &store,
            concat!(
                r#"{"proxy_mode":"custom","web_base_url":"https://omt.test/","#,
                r#""proxy_url":"http://alice:s3cret@proxy.lan:3128","update_enabled":true}"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644)).unwrap();

        let credentials = proxy_config::ProxyCredentials::default();
        harden_config_at_startup(Some(&store), &credentials);

        assert_eq!(file_mode(&store), 0o600);
        let on_disk = std::fs::read_to_string(&store).unwrap();
        assert!(!on_disk.contains("s3cret"), "password still on disk: {on_disk}");
        assert!(on_disk.contains("http://proxy.lan:3128"), "{on_disk}");
        assert!(
            on_disk.contains("https://omt.test/") && on_disk.contains("update_enabled"),
            "other keys must survive the rewrite: {on_disk}"
        );
        let cfg: serde_json::Value = serde_json::from_str(&on_disk).unwrap();
        assert_eq!(cfg["proxy_mode"], "custom");
        // This run still authenticates …
        assert_eq!(
            proxy_config::read_proxy_config_with(Some(&store), &credentials),
            ("custom".to_string(), "http://alice:s3cret@proxy.lan:3128".to_string())
        );
        // … the page sees a placeholder …
        assert_eq!(
            proxy_config::displayed_proxy_url("http://proxy.lan:3128", &credentials),
            format!(
                "http://{}@proxy.lan:3128",
                proxy_config::CREDENTIALS_KEEP_TOKEN
            )
        );
        // … and a second startup is a no-op.
        harden_config_at_startup(Some(&store), &credentials);
        assert_eq!(std::fs::read_to_string(&store).unwrap(), on_disk);

        // The next process finds no credentials in the file and holds none.
        let next_run = proxy_config::ProxyCredentials::default();
        assert_eq!(
            proxy_config::read_proxy_config_with(Some(&store), &next_run).1,
            "http://proxy.lan:3128"
        );
        let _ = std::fs::remove_file(&store);
    }

    /// The startup step must never be in the way: a missing config file is
    /// not an error, and a file that is already owner-only is left alone.
    #[cfg(unix)]
    #[test]
    fn startup_hardening_tolerates_a_missing_or_clean_config() {
        let missing = temp_config_store("missing");
        let _ = std::fs::remove_file(&missing);
        harden_config_at_startup(Some(&missing), &proxy_config::ProxyCredentials::default());
        assert!(!missing.exists(), "nothing is created by the startup step");

        let clean = temp_config_store("clean");
        let _ = std::fs::remove_file(&clean);
        write_config_at(Some(&clean), &serde_json::json!({"proxy_mode": "system"})).unwrap();
        harden_config_at_startup(Some(&clean), &proxy_config::ProxyCredentials::default());
        assert_eq!(file_mode(&clean), 0o600);
        let _ = std::fs::remove_file(&clean);
    }

    /// issue #16 W5-07 / W9-04 (r2): startup covers the whole directory, not
    /// only the file's group/other bits — the file ends at EXACTLY 0600
    /// (a 0700 file is also wrong for a credential-bearing config), the
    /// directory at 0700, and temp copies of the config an older or crashed
    /// build left behind (`desktop.json.tmp*`, the old fixed name and the
    /// current pid-tagged one — they may hold credentials in the pre-W9-04
    /// format) are removed.
    #[cfg(unix)]
    #[test]
    fn startup_hardening_covers_the_directory_and_stale_temporaries() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("omt-harden-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let store = base.join("desktop.json");
        std::fs::write(&store, r#"{"proxy_mode":"system"}"#).unwrap();
        // A file with stray owner bits (0700): the old group/other-clearing
        // left it as-is; exact tightening makes it 0600.
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
        // The two temp shapes: the pre-4.3.x fixed name (r3-f: it carries
        // no pid, so it has no liveness criterion — it is KEPT, not
        // deleted through a directory whose past we cannot vouch for) and
        // a DEAD writer's pid-tagged one (spawn-and-reap a child for a
        // deterministically dead pid — r3: a live writer's temp is never
        // swept), both with credentials-era content.
        let mut dead_writer = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_writer.id();
        dead_writer.wait().unwrap();
        std::fs::write(base.join("desktop.json.tmp"), b"{\"proxy_url\":\"http://a:p@h:1\"}").unwrap();
        std::fs::write(base.join(format!("desktop.json.tmp.{dead_pid}-1")), b"{}").unwrap();

        harden_config_at_startup(Some(&store), &proxy_config::ProxyCredentials::default());

        assert_eq!(file_mode(&store), 0o600, "the config must be EXACTLY 0600");
        let dir_mode = std::fs::metadata(&base).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "the config directory must be 0700");
        assert!(
            base.join("desktop.json.tmp").exists(),
            "the fixed-name temp has no liveness criterion — kept, not swept"
        );
        assert!(
            !base.join(format!("desktop.json.tmp.{dead_pid}-1")).exists(),
            "the dead writer's pid-tagged temp must be removed"
        );
        // A directory with a temp-like name is NOT removed.
        std::fs::create_dir(base.join("desktop.json.tmp.dir")).unwrap();
        harden_config_at_startup(Some(&store), &proxy_config::ProxyCredentials::default());
        assert!(base.join("desktop.json.tmp.dir").is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// r3 (review omtn-p3d): a config file that is itself a symlink is
    /// refused, NOT chmodded through — set_permissions would retighten
    /// whatever the link points at. A real file still tightens.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_is_never_chmodded_through() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("omt-cfg-chmod-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let real = base.join("elsewhere.json");
        std::fs::write(&real, b"{}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = base.join("desktop.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(
            tighten_config_file_permissions(&link).is_err(),
            "a symlinked config must be refused"
        );
        let mode = std::fs::symlink_metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "the link TARGET must be left alone");

        // A real file still tightens.
        assert!(tighten_config_file_permissions(&real).is_ok());
        let mode = std::fs::symlink_metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// r3 (review omtn-p3d): the sweep only touches OUR exact temp shapes.
    /// r2 matched the bare prefix `desktop.json.tmp` and DELETED unrelated
    /// files like `desktop.json.tmp.notes`; those stay untouched now.
    #[test]
    fn stale_config_sweep_keeps_unrelated_files() {
        let dir = std::env::temp_dir().join(format!("omt-cfg-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("desktop.json.tmp.notes"), b"unrelated").unwrap();
        std::fs::write(dir.join("desktop.json.tmp-notes"), b"unrelated").unwrap();
        std::fs::write(dir.join("desktop.json"), b"config").unwrap();
        remove_stale_config_temporaries(&dir);
        assert!(dir.join("desktop.json.tmp.notes").exists(), "an unrelated file with a similar name must never be deleted");
        assert!(dir.join("desktop.json.tmp-notes").exists());
        assert!(dir.join("desktop.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3: a LIVE writer's temp is never swept — another omtn instance
    /// overlapping with this start, or our own in-flight write. r3-f: a
    /// DEAD writer's temp still goes; the legacy fixed name (no liveness
    /// criterion) is KEPT. Unix-gated: the assertions lean on `kill(pid, 0)`
    /// liveness, which only unix has.
    #[cfg(unix)]
    #[test]
    fn stale_config_sweep_keeps_live_writers_and_removes_dead_ones() {
        let dir = std::env::temp_dir().join(format!("omt-cfg-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Dead writer (spawn-and-reap a child): its temp goes.
        let mut dead_writer = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_writer.id();
        dead_writer.wait().unwrap();
        let dead_temp = dir.join(format!("desktop.json.tmp.{dead_pid}-3"));
        std::fs::write(&dead_temp, b"stale").unwrap();
        // Our own pid (an in-flight write racing this startup): never.
        let own_temp = dir.join(format!("desktop.json.tmp.{}-1", std::process::id()));
        std::fs::write(&own_temp, b"in flight").unwrap();
        // A live foreign writer (a short-lived sleep, still running).
        let mut sleeper = std::process::Command::new("sleep").arg("3").spawn().unwrap();
        let live_temp = dir.join(format!("desktop.json.tmp.{}-2", sleeper.id()));
        std::fs::write(&live_temp, b"live writer").unwrap();
        // Legacy fixed name: no liveness criterion — kept.
        std::fs::write(dir.join("desktop.json.tmp"), b"legacy").unwrap();

        remove_stale_config_temporaries(&dir);

        assert!(!dead_temp.exists(), "a dead writer's temp is swept");
        assert!(own_temp.exists(), "our own in-flight temp must never be deleted");
        assert!(live_temp.exists(), "a live writer's temp must never be deleted");
        assert!(
            dir.join("desktop.json.tmp").exists(),
            "the legacy fixed name has no liveness criterion — kept"
        );
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3-f (review omtn-p3d-r3 [P2]): the Windows twin. There is no
    /// portable liveness probe there — every pid-scoped temp is treated as
    /// live and KEPT (a deleted mid-write temp would break the writer),
    /// and the fixed name is kept like on unix. The positive case the
    /// review asked for: a pid-shaped file SURVIVES the sweep on this
    /// platform.
    #[cfg(not(unix))]
    #[test]
    fn stale_config_sweep_keeps_live_writers_and_removes_dead_ones() {
        let dir = std::env::temp_dir().join(format!("omt-cfg-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A pid that is PROVABLY dead (a reaped child) would still be kept:
        // the probe conservatively reports every pid alive.
        let mut dead_writer = std::process::Command::new("cmd").args(["/C", "exit"]).spawn().unwrap();
        let dead_pid = dead_writer.id();
        dead_writer.wait().unwrap();
        let dead_temp = dir.join(format!("desktop.json.tmp.{dead_pid}-3"));
        std::fs::write(&dead_temp, b"stale").unwrap();
        let own_temp = dir.join(format!("desktop.json.tmp.{}-1", std::process::id()));
        std::fs::write(&own_temp, b"in flight").unwrap();
        std::fs::write(dir.join("desktop.json.tmp"), b"legacy").unwrap();

        remove_stale_config_temporaries(&dir);

        assert!(
            dead_temp.exists(),
            "a pid-scoped temp is kept even for a provably dead pid (no liveness probe)"
        );
        assert!(own_temp.exists());
        assert!(dir.join("desktop.json.tmp").exists(), "the fixed name is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3: the sweep runs only in a directory we can vouch for — tighten
    /// refuses a symlinked (or foreign-owned, or non-dir) path and harden
    /// SKIPS the sweep instead of deleting through it. (r3-f: this test
    /// used to share the `omt-cfg-link-{pid}` temp path with the
    /// chmod-through test — one made it a directory, the other a symlink,
    /// and 30 parallel rounds failed 27 times on `AlreadyExists`. Every
    /// test now owns its temp path.)
    #[cfg(unix)]
    #[test]
    fn an_untrusted_config_directory_skips_the_sweep() {
        let real = std::env::temp_dir().join(format!("omt-cfg-sweep-real-{}", std::process::id()));
        let link = std::env::temp_dir().join(format!("omt-cfg-sweep-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&real);
        let _ = std::fs::remove_file(&link);
        std::fs::create_dir_all(&real).unwrap();
        // A dead writer's pid-tagged temp — the shape the sweep DOES remove
        // in a trusted directory (the legacy fixed name is kept since r3-f,
        // so it can no longer demonstrate a sweep ran).
        let mut dead_writer = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_writer.id();
        dead_writer.wait().unwrap();
        let dead_temp = real.join(format!("desktop.json.tmp.{dead_pid}-1"));
        std::fs::write(&dead_temp, b"stale").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let store = link.join("desktop.json");
        std::fs::write(&store, r#"{"proxy_mode":"system"}"#).unwrap();

        assert!(
            tighten_config_dir_permissions(&link).is_err(),
            "the symlinked directory must fail the trust check"
        );
        harden_config_at_startup(Some(&store), &proxy_config::ProxyCredentials::default());
        assert!(
            dead_temp.exists(),
            "the sweep must be skipped through an untrusted (symlinked) directory"
        );
        // The trusted real directory still sweeps (controls for the file
        // having survived for the wrong reason).
        harden_config_at_startup(Some(&real.join("desktop.json")), &proxy_config::ProxyCredentials::default());
        assert!(
            !dead_temp.exists(),
            "the trusted directory sweep still removes the stale temp"
        );
        let _ = std::fs::remove_dir_all(&real);
        let _ = std::fs::remove_file(&link);
    }

    /// r3-f (review omtn-p3d-r3 [P2]): the parser accepts ONLY the shapes
    /// the writer emits — canonical decimal pid and generation. An
    /// overflowing pid used to parse as `Some(None)` (the old fixed-name
    /// value), skipped the liveness check and deleted ordinary files shaped
    /// like ours; leading-zero pids probed the WRONG pid. The sweep test
    /// proves the sweep-level behavior: every uncertain shape is kept, the
    /// canonical dead-writer shape is removed.
    #[test]
    fn config_temp_parsing_accepts_only_the_writers_own_shapes() {
        // Parser level: canonical shapes parse, everything else is None.
        use super::{canonical_decimal, config_temp_writer_pid};
        assert_eq!(config_temp_writer_pid("desktop.json.tmp.123-0"), Some(123));
        assert_eq!(config_temp_writer_pid("desktop.json.tmp.123-45"), Some(123));
        assert_eq!(config_temp_writer_pid("desktop.json.tmp.0-0"), Some(0));
        // r3-g: the generation's full writer type range is accepted — the
        // u64 maximum IS a value the AtomicU64 writer can emit…
        assert_eq!(
            config_temp_writer_pid("desktop.json.tmp.123-18446744073709551615"),
            Some(123)
        );
        // The legacy fixed name: no pid, no liveness criterion → None (kept).
        assert_eq!(config_temp_writer_pid("desktop.json.tmp"), None);
        // Not-the-writer's shapes → None, kept.
        for uncertain in [
            "desktop.json.tmp.0123-1",          // leading-zero pid
            "desktop.json.tmp.99999999999-1",   // pid overflows u32 (the old Some(None) trap)
            "desktop.json.tmp.123-007",         // leading-zero generation
            "desktop.json.tmp.123-",            // empty generation
            "desktop.json.tmp.-1",              // empty pid
            "desktop.json.tmp.1-2-3",           // generation with a dash
            "desktop.json.tmp.1x2-3",           // non-digit pid
            // r3-g: one step past u64::MAX — decimal-shaped, but the writer's
            // AtomicU64 can never emit it.
            "desktop.json.tmp.123-18446744073709551616",
            "desktop.json.tmp.notes",           // unrelated name (r3)
            "desktop.json.tmp-notes",           // unrelated name (r3)
        ] {
            assert_eq!(
                config_temp_writer_pid(uncertain),
                None,
                "{uncertain} must not parse as one of ours"
            );
        }
        // canonical_decimal: the number contract the writer's formatter
        // gives (std decimal formatting never emits leading zeros).
        assert!(canonical_decimal("0"));
        assert!(canonical_decimal("123"));
        assert!(!canonical_decimal(""));
        assert!(!canonical_decimal("007"));
        assert!(!canonical_decimal("1x"));
        assert!(!canonical_decimal("-1"));

    }

    /// r3-g (review omtn-p3d-r4 [P2]): the sweep-level half of the parser
    /// test. It is UNIX-ONLY: removing a dead writer's temp needs
    /// `kill(pid, 0)`, and the non-unix product policy is the opposite —
    /// every pid-scoped temp is kept (no portable liveness probe). The old
    /// shared test ran `true` and demanded deletion on Windows too, which
    /// contradicted production. Parsing stays covered above on every
    /// platform; the platform-specific sweep verdict lives here / in the
    /// `cfg(not(unix))` twin.
    #[cfg(unix)]
    #[test]
    fn stale_config_sweep_removes_only_the_writers_canonical_shape() {
        // Every uncertain shape SURVIVES, the canonical dead writer's temp
        // goes.
        let dir = std::env::temp_dir().join(format!("omt-cfg-parse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut dead_writer = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = dead_writer.id();
        dead_writer.wait().unwrap();
        let dead_temp = dir.join(format!("desktop.json.tmp.{dead_pid}-7"));
        std::fs::write(&dead_temp, b"stale").unwrap();
        let kept = [
            "desktop.json.tmp",
            "desktop.json.tmp.0123-1",
            "desktop.json.tmp.99999999999-1",
            "desktop.json.tmp.123-007",
            "desktop.json.tmp.123-18446744073709551616",
            "desktop.json.tmp.notes",
        ];
        for name in kept {
            std::fs::write(dir.join(name), b"keep me").unwrap();
        }
        super::remove_stale_config_temporaries(&dir);
        assert!(!dead_temp.exists(), "the canonical dead-writer temp is swept");
        for name in kept {
            assert!(
                dir.join(name).exists(),
                "an uncertain shape must be kept: {name}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// r3-f (review omtn-p3d-r3 [P2]): the FIRST config write creates its
    /// parent chain PRIVATE (0700) — create_dir_all would have used the
    /// default mode (0777 & ~umask = 0755), leaving the chain world-
    /// readable until a later hardening pass. The startup hardening runs
    /// BEFORE the first write (it only tightens an EXISTING leaf), so the
    /// write path itself must create 0700. Pre-existing ancestors are not
    /// touched by this call (owner follow-up for the chain, see summary).
    #[cfg(unix)]
    #[test]
    fn the_first_config_write_creates_a_private_parent_chain() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("omt-cfg-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let store = root.join("config/key-registry/desktop.json");
        super::write_config_at(Some(&store), &serde_json::json!({"proxy_mode": "system"})).unwrap();
        for component in ["config", "config/key-registry"] {
            let mode = std::fs::symlink_metadata(root.join(component))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode,
                0o700,
                "first-created component {component} must be 0700, got {mode:o}"
            );
        }
        let file_mode = std::fs::symlink_metadata(&store).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "the config file itself must be 0600");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The wiring: `main` runs the startup step before the Tauri app (and
    /// so before any window build reads the proxy config).
    #[test]
    fn startup_hardening_runs_before_the_app_is_built() {
        let source = include_str!("main.rs");
        let main = source
            .split("\nfn main() {")
            .nth(1)
            .expect("main should be defined");
        let at = |needle: &str| {
            main.lines()
                .position(|line| line.contains(needle) && !line.trim_start().starts_with("//"))
                .unwrap_or_else(|| panic!("main lost `{needle}`"))
        };
        assert!(
            at("harden_config_at_startup(") < at("tauri::Builder::default()"),
            "harden_config_at_startup must run before the Tauri builder"
        );
    }

    #[test]
    fn desktop_shell_init_script_handles_macos_command_r_reload() {
        let script = desktop_shell_init_script(None);
        assert!(
            script.contains("metaKey"),
            "missing mac shortcut modifier guard"
        );
        assert!(
            script.contains("location.reload"),
            "missing shell reload action"
        );
        assert!(
            script.contains("platform === 'macos'"),
            "missing mac platform gate"
        );
        assert!(
            script.contains("__OMT_SHELL_INVOKE__"),
            "missing invoke bridge injection"
        );
    }

    #[test]
    fn desktop_shell_init_script_hands_cmd_r_to_the_page_first() {
        let script = desktop_shell_init_script(None);
        // The page-side handler wins when present (confirm dialog about
        // losing in-page state); old bundles without it fall back to the
        // direct reload.
        let handler_pos = script
            .find("__omtHandleShellReload")
            .expect("missing page reload handler probe");
        let fallback_pos = script
            .rfind("window.location.reload();")
            .expect("missing fallback reload");
        assert!(
            handler_pos < fallback_pos,
            "handler probe must run before the fallback reload"
        );
        // preventDefault must stay unconditional (before the handler branch):
        // the cancel path must never let WKWebView's default reload through.
        let prevent_pos = script
            .find("event.preventDefault();")
            .expect("missing preventDefault");
        assert!(
            prevent_pos < handler_pos,
            "preventDefault must precede the handler probe"
        );
    }

    #[test]
    fn desktop_registers_omta_hot_swap_and_startup_watchdog() {
        let source = include_str!("main.rs");
        assert!(
            source.contains("async fn omta_update_activate_now"),
            "missing hot-swap command"
        );
        let registry = source
            .split("invoke_handler(tauri::generate_handler![")
            .nth(1)
            .expect("generate_handler block should be present");
        assert!(
            registry.contains("omta_update_activate_now"),
            "hot-swap command not registered"
        );
        // The hot-swap success path must arm the rollback watchdog for
        // all omta windows (generation-guarded shared impl), and startup
        // activation must arm too — a bad bundle must not white-screen.
        // Anchor on the full signature: the bare name also appears in this
        // test's own string literals, which would split the wrong way.
        let cmd = source
            .split("async fn omta_update_activate_now(\n")
            .nth(1)
            .expect("hot-swap command body");
        assert!(
            cmd.contains("spawn_omta_health_watchdog"),
            "hot-swap success path must arm the health-check watchdog"
        );
        assert!(
            cmd.contains("move || reload_omta_windows(&rollback_app, None)")
                && cmd.contains("reload_omta_windows(&app_handle, Some(window.label()))"),
            "activation and rollback must reload every affected omta window"
        );
        let setup = source
            .split(".setup(move |app|)")
            .nth(1)
            .expect("setup block should be present");
        assert!(
            setup.contains("spawn_omta_health_watchdog"),
            "startup HealthCheck must arm the watchdog too"
        );
    }

    /// issue #16 W5-11 (r2): every desktop window gets the paste-gesture
    /// gate for `clipboard_read_image` as its own block at the end of the
    /// init script — the mac Cmd+R handler above it is untouched. The script
    /// REPORTS keystrokes; it carries no ticket, no deadline, nothing a
    /// compromised page could redeem.
    #[test]
    fn desktop_shell_init_script_carries_the_clipboard_paste_gate() {
        let script = desktop_shell_init_script(None);
        assert!(
            script.contains("Object.defineProperty(window, '__omtReadClipboardImage'"),
            "the page needs the gated reader"
        );
        assert!(script.contains("if (!event.isTrusted) return;"));
        assert!(
            script.contains("invoke('clipboard_note_paste_key')"),
            "trusted keystrokes are reported to the native gate"
        );
        let gate = script
            .find("__omtReadClipboardImage")
            .expect("gate block present");
        let reload = script
            .rfind("window.location.reload();")
            .expect("mac reload handler");
        assert!(reload < gate, "the gate is appended after the existing script");
        // The loader's document rewrite runs the script a second time on
        // the same window with every listener cleared: the second pass must
        // re-register the keydown listener while keeping the reader
        // define-once (r2's early return stranded the listener).
        assert!(
            script.contains("window.addEventListener('keydown'"),
            "a second injection must re-register the report listener"
        );
        assert!(
            script.contains("__omtPasteKeyReported"),
            "one keystroke must stay one report across re-registration"
        );
        // No secret and no expiry arithmetic in the page's JS world.
        assert!(!script.to_lowercase().contains("ticket"));
        // r3-f (review omtn-p3d-r3 [P2]): the loader's document rewrite
        // fires no second native load event, so the injection itself opens
        // the invalidation point — every document start revokes the window's
        // unconsumed registration, BEFORE the report listener registers.
        assert!(
            script.contains("invoke('clipboard_document_start')"),
            "each document start must revoke the window's stale registration"
        );
        let handler = include_str!("main.rs")
            .split("\nfn main() {")
            .nth(1)
            .expect("main should be defined")
            .contains("clipboard::clipboard_document_start,");
        assert!(
            handler,
            "the invalidation command must be registered in the invoke handler"
        );
    }

    /// issue #16 W5-11 (r2): the first revision kept the read ticket fresh
    /// with an eval push on every page load and a rotation timer — the
    /// ticket crossed the page trust boundary on every one of those paths.
    /// None of that machinery may remain: the authorization lives on the
    /// native side only. (`on_page_load` returns in r3 for the OPPOSITE
    /// direction — revoking the window's unconsumed authorization at
    /// navigation start; the ban below covers only the ticket verbs.)
    /// (The non-test code is the slice BEFORE the test module plus the
    /// slice AFTER `fn main` — in this file the test module sits between
    /// them, and the test's own literals must not count.)
    #[test]
    fn clipboard_ticket_distribution_is_gone() {
        let source = include_str!("main.rs");
        let before_tests = source
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .expect("the test module should be present");
        let after_main = source
            .split("\nfn main() {")
            .nth(1)
            .expect("main should be defined");
        for (name, slice) in [("before the test module", before_tests), ("after fn main", after_main)] {
            let hits: Vec<&str> = slice
                .lines()
                .filter(|line| {
                    ["push_ticket", "rotate_ticket", "TICKET_ROTATION_INTERVAL"]
                        .iter()
                        .any(|marker| line.contains(marker))
                })
                .collect();
            assert!(
                hits.is_empty(),
                "ticket distribution must be gone ({name}):\n{}",
                hits.join("\n")
            );
        }
    }

    /// issue #16 W5-11 (r3, r3-f): the destroy handler and the page-load
    /// hook must call the revocation helpers — the gate method alone would
    /// be dead code. The helpers' BEHAVIOR (Destroyed/Started revoke,
    /// Focused/Finished do not) is covered by
    /// `production_wiring_revokes_the_authorization_on_destroy_and_navigation_start`
    /// in clipboard.rs; this pin keeps `main` calling them (the closures
    /// themselves need a running app). (Source-level pin.)
    #[test]
    fn paste_authorization_is_revoked_on_window_destroy_and_page_load() {
        let source = include_str!("main.rs");
        // The builder chain lives inside `fn main`, which sits AFTER the
        // test module in this file.
        let after_main = source
            .split("\nfn main() {")
            .nth(1)
            .expect("main should be defined");
        assert!(
            after_main.contains("revoke_paste_authorization_on_window_event("),
            "the destroy handler must call the window-event wiring helper"
        );
        assert!(
            after_main.contains("clipboard::paste_gate(),")
                && after_main.contains("window.label(),")
                && after_main.contains("                event,"),
            "the destroy wiring must pass the process gate, the window label and the event"
        );
        assert!(
            after_main.contains("revoke_paste_authorization_on_page_load("),
            "the page-load hook must call the page-load wiring helper"
        );
        assert!(
            after_main.contains("payload.event()"),
            "the page-load wiring must pass the actual load event (its Started arm revokes)"
        );
    }

    #[test]
    fn desktop_shell_init_script_injects_desktop_identity_compat() {
        let script = desktop_shell_init_script(None);
        assert!(
            script.contains("__omtPatchDesktopIdentityCompat"),
            "missing compat patch helper"
        );
        // gitea#5 B2-a: the shell-owned reader replaces even page-owned
        // implementations (they swallow errors into null), discriminates a
        // keyRef snapshot from the legacy actionCtx, surfaces
        // identity_context_required with a readable recovery entry, and
        // forwards the snapshot to the unlock retry.
        assert!(script.contains("__omtShellOwned"), "shell-owned marker");
        assert!(
            script.contains("'scope' in arg || 'deviceId' in arg || 'global' in arg"),
            "keyRef/actionCtx discrimination"
        );
        assert!(
            script.contains("identity_context_required"),
            "context-required readable recovery"
        );
        assert!(
            script.contains("showMessage(title, msg, 'error')"),
            "readable message surface (real omta signature)"
        );
        assert!(script.contains("keyRef: arg"), "unlock snapshot forwarding");
        // gitea#5 r1 F9 / r2 R2-6/R2-7: prompt coordination (same key shares
        // one typing, different keys queue), every answered prompt is
        // submitted (cap on wrong-passphrase SUBMISSIONS, not prompts), and
        // the prompt names the key it unlocks.
        assert!(
            script.contains("__omtPromptCoordinator"),
            "prompt coordinator present"
        );
        assert!(
            script.contains("wrongSubmissions"),
            "wrong-passphrase submission cap"
        );
        assert!(
            script.contains("get_identity_fingerprint"),
            "prompt names the key (fingerprint from the pinned context)"
        );
        assert!(
            script.contains("if (entered === '') continue;"),
            "empty input never reaches native"
        );
        assert!(
            script.contains("Object.defineProperty(window, 'app'"),
            "missing synchronous window.app hook"
        );
        assert!(
            script.contains("get_identity_pubkey_ssh"),
            "missing native pubkey bridge command"
        );
        assert!(
            script.contains("sign_with_identity"),
            "missing native sign bridge command"
        );
        assert!(
            script.contains("unlock_identity"),
            "missing native unlock bridge command"
        );
        assert!(
            script.contains("target._nativeIdentityBridge = true"),
            "missing native identity compat flag"
        );
        assert!(
            script.contains("Object.defineProperty(target, 'cryptoReady'"),
            "missing compat cryptoReady override"
        );
        assert!(
            script.contains("target._loginSuccess = async function"),
            "missing compat login success wrapper"
        );
    }

    #[test]
    fn main_window_close_behavior_hides_to_tray_on_windows_and_macos() {
        #[cfg(any(windows, target_os = "macos"))]
        {
            assert_eq!(
                main_window_close_behavior(),
                MainWindowCloseBehavior::HideToTray
            );
            assert!(tray_enabled());
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            assert_eq!(
                main_window_close_behavior(),
                MainWindowCloseBehavior::ExitApp
            );
            assert!(!tray_enabled());
        }
    }

    #[test]
    fn auxiliary_window_close_does_not_apply_main_window_exit_policy() {
        assert_eq!(
            window_close_behavior("main", false),
            Some(main_window_close_behavior())
        );
        assert_eq!(window_close_behavior("oauth", false), None);
        assert_eq!(window_close_behavior("admin", false), None);
        assert_eq!(window_close_behavior("sensitive-confirm", false), None);
    }

    #[test]
    fn terminal_windows_close_plainly_while_others_live() {
        // With another terminal window live, every terminal window (main
        // included) closes normally — exiting on the first close would kill
        // the other windows.
        assert_eq!(window_close_behavior("main", true), None);
        assert_eq!(window_close_behavior("terminal-2", true), None);
        // The last terminal window carries the main-window semantics, no
        // matter whether it is "main" or a "terminal-N" opened later.
        assert_eq!(
            window_close_behavior("terminal-2", false),
            Some(main_window_close_behavior())
        );
    }

    #[test]
    fn terminal_window_labels_are_recognized() {
        assert!(is_terminal_window("main"));
        assert!(is_terminal_window("terminal-2"));
        assert!(!is_terminal_window("admin"));
        assert!(!is_terminal_window("oauth"));
        assert!(!is_terminal_window("sensitive-confirm"));
        assert!(!is_terminal_window(""));
    }

    #[test]
    fn session_ids_for_terminal_windows_are_strict() {
        assert!(valid_session_id("abc-DEF_123"));
        assert!(valid_session_id("p_0123456789abcdef~dev1~sess-1"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("a~~b"));
        assert!(!valid_session_id("a~b~c~d"));
        assert!(!valid_session_id("a b"));
        assert!(!valid_session_id("a&reset=1"));
        assert!(!valid_session_id("a#"));
        assert!(!valid_session_id(&"x".repeat(129)));
    }

    #[test]
    fn split_layout_ids_are_safe_in_window_labels_and_query_strings() {
        assert!(valid_split_layout_id("legacy"));
        assert!(valid_split_layout_id("a13df3a35fb749ef98525a7245c2ac5a"));
        assert!(!valid_split_layout_id("a13df3a35fb749ef98525a7245c2ac5&"));
        assert!(!valid_split_layout_id("legacy#"));
        assert!(!valid_split_layout_id(""));
    }

    #[test]
    fn split_window_labels_retain_the_legacy_workspace_identity() {
        assert_eq!(split_window_layout("terminal-split-3"), Some("legacy"));
        assert_eq!(split_window_layout("terminal-split-4-legacy"), Some("legacy"));
        let id = "a13df3a35fb749ef98525a7245c2ac5a";
        assert_eq!(split_window_layout(&format!("terminal-split-8-{id}")), Some(id));
        assert_eq!(split_window_layout("terminal-4"), None);
    }

    #[test]
    fn split_window_history_retains_the_previous_launch_until_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("split-windows.json");
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        write_config_at(Some(&path), &serde_json::json!({ "layouts": [first, second, "bad"] })).unwrap();
        let mut history = SplitWindowHistory::from_disk(Some(&path));
        history.update("main", Some(&first));
        history.update("terminal-split-2", Some(&second));
        history.update("terminal-split-2", Some(&second));
        assert_eq!(history.layouts(), vec![first.clone(), second.clone()]);
        history.update("main", None);
        history.save(Some(&path)).unwrap();
        assert_eq!(history.previous.take().unwrap(), vec![first, second.clone()]);
        assert!(history.previous.is_none());
        let next_launch = SplitWindowHistory::from_disk(Some(&path));
        assert_eq!(next_launch.previous.unwrap(), vec![second]);
    }

    #[test]
    fn shell_loader_replaces_the_document_once_without_navigating_origin() {
        for loader in [
            include_str!("../../omta-loader/admin.html"),
            include_str!("../../omta-loader/index.html"),
            include_str!("../../omta-loader/oauth-callback.html"),
            include_str!("../../omta-loader/onboarding.html"),
            include_str!("../../omta-loader/terminal.html"),
            include_str!("../../omta-loader/trusted-devices.html"),
        ] {
            assert!(loader.contains("async function waitForNativeBridge()"));
            assert!(loader.contains("const invoke = await waitForNativeBridge()"));
            assert!(loader.contains("'omta_load_entry'"));
            assert_eq!(loader.matches("document.open()").count(), 1);
            assert_eq!(loader.matches("document.write(marked)").count(), 1);
            // Cold-start entry-boot verification: a marker script is injected
            // after <head>; if the written document's scripts never ran, a
            // bounded location.reload() re-runs the entry (never replace).
            assert!(loader.contains("window.__omtEntryBooted"));
            assert!(loader.contains("omtEntryBootReloads"));
            assert!(loader.contains("location.reload()"));
            assert!(!loader.contains("location.replace"));
            assert!(!loader.contains("app.init"));
            // Startup status layer (mirrors omta's connecting overlay; template
            // is crates/omtn-loader.html, copied to 6 entries by `make assemble`).
            assert!(loader.contains("omt-startup"));
            assert!(loader.contains("setStartupMessage"));
            assert!(loader.contains("omta_update_get_status"));
            // gitea#19: document.write reuses the window, so the previously
            // written entry's assets-version global would survive into the
            // next document and masquerade as the live version whenever the
            // new entry's own stamp script is dropped by the write race. The
            // loader must clear it before writing (the written entry re-stamps
            // it; absent reads as "unknown", never as a wrong version).
            assert!(loader.contains("window.__OMT_WEB_ASSETS_VERSION__ = undefined"));
        }
    }

    #[test]
    fn embedded_omta_fallback_is_restricted_to_known_entrypoints() {
        for entry in [
            "admin.html",
            "index.html",
            "oauth-callback.html",
            "onboarding.html",
            "terminal.html",
            "trusted-devices.html",
        ] {
            assert!(
                !embedded_omta_entry(entry).unwrap().trim().is_empty(),
                "missing embedded fallback for {entry}"
            );
        }
        assert!(embedded_omta_entry("../terminal.html").is_err());
    }

    #[test]
    fn oauth_popup_intercepts_exact_shared_callback_before_network() {
        let state = "a".repeat(64);
        let callback = Url::parse("https://app.example.test/omt/oauth-callback/github").unwrap();
        let nav = Url::parse(&format!(
            "https://app.example.test/omt/oauth-callback/github?code=ok&state={state}"
        ))
        .unwrap();
        assert_eq!(
            oauth_navigation_action(&nav, &callback, &state, "https://github.com"),
            OAuthNavigationAction::Callback {
                code: Some("ok".to_string()),
                state,
                error: None,
                message: None,
            }
        );
    }

    #[test]
    fn oauth_popup_intercepts_fixed_native_callback() {
        let state = "b".repeat(64);
        let callback = Url::parse("https://tauri.localhost/oauth-callback/feishu").unwrap();
        let nav = Url::parse(&format!(
            "https://tauri.localhost/oauth-callback/feishu?code=ok&state={state}"
        ))
        .unwrap();
        assert!(matches!(
            oauth_navigation_action(&nav, &callback, &state, "https://accounts.feishu.cn"),
            OAuthNavigationAction::Callback { code: Some(_), .. }
        ));
    }

    #[test]
    fn oauth_callback_resource_filter_is_broad_but_callback_match_is_exact() {
        let callback = Url::parse("https://app.example.test/omt/oauth-callback/github").unwrap();
        assert_eq!(oauth_callback_resource_filter(), "*");
        // Issue #18 review P1-8: same origin, different mount is a DIFFERENT
        // profile's API root and must not be accepted as this one's callback.
        let base = url::Url::parse("https://omts.example.com/omt-a/").unwrap();
        let sibling = url::Url::parse("https://omts.example.com/omt-b/oauth-callback").unwrap();
        assert!(!url_under_mount(&sibling, &base));
        let own = url::Url::parse("https://omts.example.com/omt-a/oauth-callback").unwrap();
        assert!(url_under_mount(&own, &base));
        let root = url::Url::parse("https://omts.example.com/").unwrap();
        assert!(url_under_mount(&sibling, &root));

        assert!(is_exact_oauth_callback(
            &Url::parse("https://app.example.test/omt/oauth-callback/github?code=ok").unwrap(),
            &callback
        ));
        assert!(!is_exact_oauth_callback(
            &Url::parse("https://app.example.test/omt/oauth-callback/github-evil?code=ok").unwrap(),
            &callback
        ));
    }

    #[test]
    fn oauth_popup_blocks_callback_with_wrong_state_or_path() {
        let state = "c".repeat(64);
        let callback = Url::parse("https://tauri.localhost/oauth-callback/feishu").unwrap();
        let wrong_state =
            Url::parse("https://tauri.localhost/oauth-callback/feishu?code=ok&state=wrong")
                .unwrap();
        assert_eq!(
            oauth_navigation_action(&wrong_state, &callback, &state, "https://open.feishu.cn"),
            OAuthNavigationAction::Block
        );
        let wrong_path = Url::parse(&format!(
            "https://tauri.localhost/oauth-callback/other?code=ok&state={state}"
        ))
        .unwrap();
        assert_eq!(
            oauth_navigation_action(&wrong_path, &callback, &state, "https://open.feishu.cn"),
            OAuthNavigationAction::Block
        );
    }

    #[test]
    fn oauth_popup_reads_auth_code_parameter_for_dingtalk() {
        let state = "d".repeat(64);
        let callback = Url::parse("https://tauri.localhost/oauth-callback/dingtalk").unwrap();
        let nav = Url::parse(&format!(
            "https://tauri.localhost/oauth-callback/dingtalk?authCode=dingtalk-ok&state={state}"
        ))
        .unwrap();
        assert_eq!(
            oauth_navigation_action(&nav, &callback, &state, "https://open-dev.dingtalk.com"),
            OAuthNavigationAction::Callback {
                code: Some("dingtalk-ok".to_string()),
                state,
                error: None,
                message: None,
            }
        );
    }

    #[test]
    fn oauth_navigation_allows_dingtalk_login_host_but_not_other_hosts() {
        let callback = Url::parse("https://tauri.localhost/oauth-callback/dingtalk").unwrap();
        let state = "e".repeat(64);
        let authz = "https://open-dev.dingtalk.com";
        let login = Url::parse("https://login.dingtalk.com/oauth2/auth?client_id=x").unwrap();
        assert_eq!(
            oauth_navigation_action(&login, &callback, &state, authz),
            OAuthNavigationAction::Allow
        );
        let evil = Url::parse("https://evil.example.com/steal").unwrap();
        assert_eq!(
            oauth_navigation_action(&evil, &callback, &state, authz),
            OAuthNavigationAction::Block
        );
    }

    #[test]
    fn oauth_navigation_allows_feishu_doubao_sso_host() {
        let callback = Url::parse("https://tauri.localhost/oauth-callback/feishu").unwrap();
        let state = "e".repeat(64);
        let authz = "https://accounts.feishu.cn";
        let sso = Url::parse(
            "https://accounts.doubao.com/flow-account/oauth/authorize?\
             biz_name=feishu&prompt=none",
        )
        .unwrap();
        assert_eq!(
            oauth_navigation_action(&sso, &callback, &state, authz),
            OAuthNavigationAction::Allow
        );
        // Nearby hosts stay out: only the SSO origin is part of the flow.
        let evil = Url::parse("https://doubao.com.evil.example/steal").unwrap();
        assert_eq!(
            oauth_navigation_action(&evil, &callback, &state, authz),
            OAuthNavigationAction::Block
        );
    }

    /// Sources-rewrite gate matrix (codex review round-2 #01/#02/#06): the
    /// gate is a pure value comparison over normalized snapshots, the
    /// official URL normalizes to "no stored field", and the concurrent
    /// re-gate / confirmed-baseline refusal are covered by the payload
    /// shape these tests pin.
    #[test]
    fn omtn_channel_gate_matrix() {
        use base64::Engine as _;
        let key_a = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        let key_b = base64::engine::general_purpose::STANDARD.encode([2u8; 32]);
        let default_cfg = serde_json::json!({});
        let current = omtn_channel_state_from_value(&default_cfg);

        // Retyping the official URL = no change: no confirm, and the stored
        // shape stays ABSENT (the official URL can never reappear as a
        // phantom custom channel — round-2 #06).
        let candidate = resolve_omtn_channel_candidate(
            &default_cfg,
            Some(shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL),
            None,
        )
        .expect("official URL resolves");
        assert_eq!(candidate.stored_catalog_url, None);
        assert!(!omtn_channel_change_requires_confirm(&current, &candidate));

        // Switching HTTPS mirror URL while keeping the exact same signing key
        // does not require confirmation; rotating or clearing a pinned key
        // always confirms.
        let custom = "https://mirror.example.com/omtd/metainfo.json";
        let candidate = resolve_omtn_channel_candidate(&default_cfg, Some(custom), None)
            .expect("custom URL resolves");
        assert_eq!(candidate.stored_catalog_url.as_deref(), Some(custom));
        assert!(!omtn_channel_change_requires_confirm(&current, &candidate));
        let custom_cfg = serde_json::json!({
            "omtn_update_catalog_url": custom,
            "omtn_update_pubkey_b64": key_a,
        });
        let reset = resolve_omtn_channel_candidate(&custom_cfg, Some(""), Some(""))
            .expect("reset resolves");
        assert_eq!(reset.stored_catalog_url, None);
        assert_eq!(reset.pubkey_b64, None);
        assert!(omtn_channel_change_requires_confirm(
            &omtn_channel_state_from_value(&custom_cfg),
            &reset,
        ));

        // Key rotation / first set / clearing all confirm; an UNTOUCHED key
        // (None) inherits and does not confirm on its own.
        let rotate = resolve_omtn_channel_candidate(&custom_cfg, None, Some(&key_b))
            .expect("rotation resolves");
        assert!(omtn_channel_change_requires_confirm(
            &omtn_channel_state_from_value(&custom_cfg),
            &rotate,
        ));
        let first_pin = resolve_omtn_channel_candidate(&default_cfg, None, Some(&key_a))
            .expect("first pin resolves");
        assert!(omtn_channel_change_requires_confirm(&current, &first_pin));

        // A stored copy of the OFFICIAL URL reads as the default channel:
        // an enabled-only save after that must NOT confirm (the round-2 #06
        // regression — presence-based reads mislabeled it custom forever).
        let official_stored = serde_json::json!({
            "omtn_update_catalog_url": shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL,
        });
        let state = omtn_channel_state_from_value(&official_stored);
        assert_eq!(
            state.catalog_url,
            shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL
        );
        let unchanged =
            resolve_omtn_channel_candidate(&official_stored, None, None).expect("no-op resolves");
        assert!(!omtn_channel_change_requires_confirm(&state, &unchanged));

        // The confirmed payload binds the full candidate: applying it to a
        // config whose channel moved since must REFUSE (round-2 #02). The
        // pure core takes the config VALUE — the wrapper reads/writes the
        // real desktop.json and must stay out of unit tests.
        let mut moved = serde_json::json!({
            "omtn_update_catalog_url": "https://elsewhere.example.com/metainfo.json",
        });
        let err = apply_confirmed_omtn_update_source_to_value(
            &mut moved,
            &serde_json::json!({
                "expected": {
                    "catalog_url": shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL,
                    "pubkey_b64": null,
                },
                "candidate": { "catalog_url": custom, "pubkey_b64": key_b },
                "enabled": true,
            }),
        )
        .expect_err("baseline mismatch must refuse");
        assert!(
            err.contains("changed since confirmation"),
            "unexpected err: {err}"
        );
        // And a matching baseline applies the full candidate (normalized
        // write: the official URL stores NOTHING — round-2 #06 again).
        let mut fresh = serde_json::json!({});
        apply_confirmed_omtn_update_source_to_value(
            &mut fresh,
            &serde_json::json!({
                "expected": {
                    "catalog_url": shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL,
                    "pubkey_b64": null,
                },
                "candidate": { "catalog_url": null, "pubkey_b64": key_a },
                "enabled": false,
            }),
        )
        .expect("matching baseline applies");
        assert!(fresh.get("omtn_update_catalog_url").is_none());
        assert_eq!(
            fresh["omtn_update_pubkey_b64"].as_str(),
            Some(key_a.as_str())
        );
        assert_eq!(
            fresh["omtn_startup_check_enabled"],
            serde_json::json!(false)
        );

        // Unified mirror commit must refuse if omta baseline drifted since confirm,
        // and require_no_confirm=true must block custom non-official mirror bypass.
        let mut drifted_omta = serde_json::json!({
            "omta_manifest_url": "https://other.example.com/omta-update.json",
        });
        let drift_err = apply_confirmed_mirror_channel_to_value(
            &mut drifted_omta,
            &serde_json::json!({
                "omta_config": { "update_enabled": true, "manifest_url": "https://custom.example.com/omta-update.json", "allow_http": false },
                "expected_omta": { "manifest_url": null, "allow_http": false, "pinned_pubkey_b64": BUILTIN_OMTA_PUBKEY_B64 },
            }),
            false,
        )
        .expect_err("drifted omta baseline must refuse");
        assert!(drift_err.contains("changed since confirmation"), "err: {drift_err}");

        let mut custom_direct = serde_json::json!({});
        let baseline_omta = omtn_shell::validate_update_config(
            read_omta_update_config_from_value(&custom_direct),
            None,
            BUILTIN_OMTA_PUBKEY_B64,
        )
        .unwrap();
        // Same signing key on an HTTPS custom mirror applies directly without confirm.
        apply_confirmed_mirror_channel_to_value(
            &mut custom_direct,
            &serde_json::json!({
                "omta_config": { "update_enabled": true, "manifest_url": "https://custom.example.com/omta-update.json", "allow_http": false },
                "expected_omta": {
                    "manifest_url": baseline_omta.manifest_url,
                    "allow_http": baseline_omta.allow_http,
                    "pinned_pubkey_b64": baseline_omta.pinned_pubkey_b64,
                },
            }),
            true,
        )
        .expect("custom HTTPS mirror with unchanged signing key applies directly");

        // Rotating the signing key MUST NOT bypass confirm.
        let mut rotated_direct = serde_json::json!({});
        let direct_err = apply_confirmed_mirror_channel_to_value(
            &mut rotated_direct,
            &serde_json::json!({
                "omta_config": {
                    "update_enabled": true,
                    "manifest_url": "https://custom.example.com/omta-update.json",
                    "allow_http": false,
                    "pinned_pubkey_b64": key_b,
                },
                "expected_omta": {
                    "manifest_url": baseline_omta.manifest_url,
                    "allow_http": baseline_omta.allow_http,
                    "pinned_pubkey_b64": baseline_omta.pinned_pubkey_b64,
                },
            }),
            true,
        )
        .expect_err("rotated signing key must not bypass confirm");
        assert!(direct_err.contains("gate check"), "err: {direct_err}");
    }

    /// gitea#27: the self-update check reads the signed catalog from the
    /// release-omtn component repo (every train publishes it; the old
    /// release-omtc home went stale on omtc-less trains — 2026-09-20
    /// catalog-stranding fix). The full literals are asserted so a typo in
    /// the constants or a move of the catalog can never slip through. The
    /// catalog constant moved to shell_config with the configurable-channel
    /// work (sources rewrite) — the literal stays pinned here.
    #[test]
    fn omtn_self_check_pins_the_signed_catalog_and_download_page() {
        assert_eq!(
            shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL,
            "https://github.com/oh-my-term/release-omtn/releases/latest/download/metainfo.json"
        );
        assert_eq!(
            OMTN_UPDATE_DOWNLOAD_PAGE,
            "https://github.com/oh-my-term/release-omtn/releases/latest"
        );
    }

    #[test]
    fn train_version_comparison_is_dotted_numeric_and_fail_closed() {
        assert!(is_newer_train_version("3.87.0", "3.86.33"));
        assert!(is_newer_train_version("3.86.34", "3.86.33"));
        assert!(is_newer_train_version("4.0.0", "3.86.33"));
        assert!(is_newer_train_version("3.86.33.1", "3.86.33"));
        assert!(!is_newer_train_version("3.86.33", "3.86.33"));
        assert!(!is_newer_train_version("3.86.32", "3.86.33"));
        assert!(!is_newer_train_version("3.86", "3.86.0"));
        assert!(!is_newer_train_version("3.86.0", "3.86"));
        assert!(!is_newer_train_version("3.86.33", "3.86.33.1"));
        // Malformed catalog versions must never read as newer: a single bad
        // segment rejects the WHOLE version (the earlier per-segment
        // unwrap_or(0) made "4.x.0" read as [4,0,0] — a phantom update).
        assert!(!is_newer_train_version("latest", "3.86.33"));
        assert!(!is_newer_train_version("", "3.86.33"));
        assert!(!is_newer_train_version("x.y.z", "3.86.33"));
        assert!(!is_newer_train_version("4.x.0", "3.86.33"));
        assert!(!is_newer_train_version("4..0", "3.86.33"));
        // Whitespace around the whole version is trimmed, not rejected.
        assert!(is_newer_train_version(" 4.0.0 ", "3.87.0"));
        // A malformed CURRENT version also fails closed (no update prompt).
        assert!(!is_newer_train_version("3.87.0", "4.x.0"));
        // Pre-release SemVer comparisons.
        assert!(is_newer_train_version("5.11.1", "5.11.1-beta.1"));
        assert!(is_newer_train_version("5.11.1-beta.2", "5.11.1-beta.1"));
        assert!(is_newer_train_version("5.11.1-beta.10", "5.11.1-beta.2"));
        assert!(!is_newer_train_version("5.11.1-beta.1", "5.11.1"));
        assert!(!is_newer_train_version("5.9.0", "5.11.1-beta.1"));
    }

    #[test]
    fn omtn_catalog_urls_resolve_for_target_versions() {
        assert_eq!(
            resolve_omtn_catalog_urls_for_version(
                "https://github.com/oh-my-term/release-omtn/releases/latest/download/metainfo.json",
                "v5.11.1-beta.2"
            )
            .unwrap(),
            (
                "5.11.1-beta.2".to_string(),
                vec![
                    "https://github.com/oh-my-term/release-omtn/releases/download/v5.11.1-beta.2/metainfo.json"
                        .to_string()
                ]
            )
        );
        assert_eq!(
            resolve_omtn_catalog_urls_for_version(
                "https://mirror.example/share/omtd/dist/metainfo.json",
                "5.11.1-beta.2"
            )
            .unwrap(),
            (
                "5.11.1-beta.2".to_string(),
                vec![
                    "https://mirror.example/share/omtd/dist/metainfo-v5.11.1-beta.2.json".to_string(),
                    "https://mirror.example/share/omtd/dist/metainfo.json".to_string(),
                ]
            )
        );
        assert_eq!(
            resolve_omtn_catalog_urls_for_version(
                "https://mirror.example/share/omtd/metainfo.json",
                "5.11.1-beta.2"
            )
            .unwrap(),
            (
                "5.11.1-beta.2".to_string(),
                vec![
                    "https://mirror.example/share/omtd/metainfo-v5.11.1-beta.2.json".to_string(),
                    "https://mirror.example/share/omtd/dist/metainfo-v5.11.1-beta.2.json".to_string(),
                    "https://mirror.example/share/omtd/metainfo.json".to_string(),
                ]
            )
        );
        assert!(resolve_omtn_catalog_urls_for_version(
            "https://mirror.example/share/omtd/dist/metainfo.json",
            "../evil"
        )
        .is_err());
    }

    /// gitea#27: the update-channel command faces (omtn self-check trio +
    /// both candidate validators) must be registered AND covered by the app
    /// ACL (issue #182) — the source-parse mirrors
    /// desktop_registers_omta_hot_swap_and_startup_watchdog. rsplit: earlier
    /// occurrences of the anchor live inside these source-parse tests
    /// themselves, and the real registry is the LAST one in the file.
    #[test]
    fn desktop_registers_update_channel_commands_and_acl() {
        let source = include_str!("main.rs");
        let registry = source
            .rsplit("invoke_handler(tauri::generate_handler![")
            .next()
            .expect("generate_handler block should be present");
        let allowed = include_str!("../permissions/omta.toml");
        for command in [
            "omtn_update_check_settings",
            "omtn_update_check_set",
            "omtn_update_check_now",
            "omtn_store_update_check",
            "omtn_update_channel_validate",
            "omta_update_channel_validate",
        ] {
            assert!(
                registry.contains(command),
                "command `{command}` not registered in generate_handler!"
            );
            assert!(
                allowed.contains(&format!("\"{command}\"")),
                "command `{command}` absent from permissions/omta.toml — the bundled \
                 omta would get \"not allowed by ACL\" at runtime"
            );
        }
    }

    #[test]
    fn omta_zero_config_channel_defaults_to_github_releases() {
        // gitea#14: no stored config at all — the effective channel is the
        // official GitHub release channel. The full literal is asserted here
        // (not compared against the constant) so a typo in the constant can
        // never slip through a test that only mirrors it.
        assert_eq!(
            DEFAULT_OMTA_MANIFEST_URL,
            "https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json"
        );
        let config = read_omta_update_config_from_value(&serde_json::json!({}));
        assert_eq!(
            config.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert!(!omta_manifest_url_explicitly_configured(
            &serde_json::json!({})
        ));
    }

    #[test]
    fn omta_default_channel_does_not_depend_on_the_connected_server() {
        // The connected server's dist channel is no longer the default
        // (gitea#14 deploys servers WITHOUT the omtd dist bundle): a present,
        // unusable, or absent web_base_url all land on the same channel.
        for cfg in [
            serde_json::json!({}),
            serde_json::json!({ "web_base_url": "https://omt.example.com/omt4280" }),
            serde_json::json!({ "web_base_url": "not a url" }),
        ] {
            let config = read_omta_update_config_from_value(&cfg);
            assert_eq!(
                config.manifest_url.as_deref(),
                Some(DEFAULT_OMTA_MANIFEST_URL)
            );
        }
    }

    #[test]
    fn omta_manifest_url_explicit_config_wins_over_default() {
        // A stored URL — the pre-gitea#14 server dist shape included — always
        // wins over the default, so existing installs keep their channel.
        let cfg = serde_json::json!({
            "web_base_url": "https://omt.example.com/omt4280",
            "omta_manifest_url": "https://omt.example.com/omt/dist/omta-update.json",
        });
        let config = read_omta_update_config_from_value(&cfg);
        assert_eq!(
            config.manifest_url.as_deref(),
            Some("https://omt.example.com/omt/dist/omta-update.json")
        );
        assert!(omta_manifest_url_explicitly_configured(&cfg));
    }

    #[test]
    fn omta_manifest_url_blank_explicit_config_falls_back_to_default() {
        let cfg = serde_json::json!({ "omta_manifest_url": "   " });
        let config = read_omta_update_config_from_value(&cfg);
        assert_eq!(
            config.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        // A blank explicit value is indistinguishable from "never configured":
        // the effective channel is the default one.
        assert!(!omta_manifest_url_explicitly_configured(&cfg));
    }

    #[test]
    fn omta_zero_config_channel_validates_with_builtin_pin_fallback() {
        // The full read → validate chain a fresh install exercises: the
        // default URL passes URL validation and the pin falls back to the
        // builtin without any stored config.
        let builtin_pin =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7_u8; 32]);
        let view = omtn_shell::validate_update_config(
            read_omta_update_config_from_value(&serde_json::json!({})),
            None,
            Some(builtin_pin.as_str()),
        )
        .unwrap();
        assert_eq!(
            view.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert_eq!(
            view.pinned_pubkey_b64.as_deref(),
            Some(builtin_pin.as_str())
        );
        // validate cannot know provenance; the shell stamps derived-ness on
        // the view after the call (current_omta_update_config).
        assert!(!view.manifest_url_derived);
    }

    #[test]
    fn omta_submit_echoing_default_url_normalizes_to_follow() {
        let stored = serde_json::json!({});
        let submit = normalize_submitted_manifest_url(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some(DEFAULT_OMTA_MANIFEST_URL.to_string()),
                ..Default::default()
            },
            &stored,
        );
        // The echoed default must NOT be persisted as an explicit override.
        assert_eq!(submit.manifest_url, None);
        // Any other URL is a real channel decision and stays untouched — the
        // OLD server-dist default shape included: it is a decision now.
        let moved = normalize_submitted_manifest_url(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some("https://omt.example.com/omt/dist/omta-update.json".into()),
                ..Default::default()
            },
            &stored,
        );
        assert_eq!(
            moved.manifest_url.as_deref(),
            Some("https://omt.example.com/omt/dist/omta-update.json")
        );
        // With an explicit URL stored, submissions are compared as-is (no
        // default to fold to): re-submitting an explicit URL that happens to
        // equal the default must not un-store it.
        let explicit_stored = serde_json::json!({ "omta_manifest_url": DEFAULT_OMTA_MANIFEST_URL });
        let as_is = normalize_submitted_manifest_url(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some(DEFAULT_OMTA_MANIFEST_URL.to_string()),
                ..Default::default()
            },
            &explicit_stored,
        );
        assert_eq!(
            as_is.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
    }

    #[test]
    fn omta_channel_gate_compares_effective_channels_not_storage_shapes() {
        use omtn_shell::{update_channel_confirm_required, validate_update_config};
        let pin = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [3_u8; 32]);
        let stored = serde_json::json!({});
        let current = validate_update_config(
            read_omta_update_config_from_value(&stored),
            None,
            Some(pin.as_str()),
        )
        .unwrap();

        // An empty submit on a default channel projects onto the default URL
        // for the gate — no confirmation dialog for a no-op save, and the
        // displayed target is the default URL, not "none".
        let empty = validated_effective_submission(
            omtn_shell::OmtaUpdateConfig::default(),
            &stored,
            Some(pin.as_str()),
        )
        .unwrap();
        assert_eq!(
            empty.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert!(!update_channel_confirm_required(&current, &empty));
        // A BLANK string submit is "follow" too — it must not gate as
        // "URL → none" while validate would trim it to None anyway.
        let blank = validated_effective_submission(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some("   ".into()),
                ..Default::default()
            },
            &stored,
            Some(pin.as_str()),
        )
        .unwrap();
        assert_eq!(
            blank.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert!(!update_channel_confirm_required(&current, &blank));
        // Moving to another HTTPS mirror with the same signing key applies
        // without confirmation; rotating the signing key still gates.
        let moved = validated_effective_submission(
            omtn_shell::OmtaUpdateConfig {
                manifest_url: Some("https://mirror.example.com/omta-update.json".into()),
                ..Default::default()
            },
            &stored,
            Some(pin.as_str()),
        )
        .unwrap();
        assert!(!update_channel_confirm_required(&current, &moved));
        // Clearing an explicit channel back to "follow" while keeping a custom
        // pin gates when the effective signing key differs from `explicit_current`.
        let explicit_stored = serde_json::json!({
            "omta_manifest_url": "https://lan.example.com/omta-update.json",
        });
        let custom_pin =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [5_u8; 32]);
        let explicit_current = validate_update_config(
            read_omta_update_config_from_value(&explicit_stored),
            None,
            Some(pin.as_str()),
        )
        .unwrap();
        let cleared = validated_effective_submission(
            omtn_shell::OmtaUpdateConfig::default(),
            &explicit_stored,
            Some(custom_pin.as_str()),
        )
        .unwrap();
        assert!(update_channel_confirm_required(&explicit_current, &cleared));
        assert_eq!(
            cleared.manifest_url.as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
        assert_eq!(
            cleared.pinned_pubkey_b64.as_deref(),
            Some(custom_pin.as_str())
        );
    }

    #[test]
    fn omta_clearing_an_explicit_channel_persists_null_and_reads_back_default() {
        // The persisted shape for "follow the default" is null (the validated
        // raw submission), and a later read resolves it back to the default —
        // the default must never be frozen into storage as an explicit URL.
        let stored_view =
            omtn_shell::validate_update_config(omtn_shell::OmtaUpdateConfig::default(), None, None)
                .unwrap();
        let mut stored = serde_json::json!({
            "omta_manifest_url": "https://lan.example.com/omta-update.json",
        });
        write_omta_update_config_to_value(&mut stored, &stored_view);
        assert_eq!(stored["omta_manifest_url"], serde_json::Value::Null);
        assert_eq!(
            read_omta_update_config_from_value(&stored)
                .manifest_url
                .as_deref(),
            Some(DEFAULT_OMTA_MANIFEST_URL)
        );
    }

    // codex round-3 P1-2: the hot-swap activation pin must FAIL CLOSED when
    // the stored config is unreadable or corrupt (refuse + quarantine), while
    // a missing file stays the normal "no config yet" case that resolves
    // through the builtin-pin fallback, and an explicitly stored pin wins.
    #[test]
    fn activation_pin_fails_closed_on_broken_config() {
        use base64::Engine as _;

        let dir = tempfile::tempdir().unwrap();
        let explicit_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let explicit_pin = base64::engine::general_purpose::STANDARD
            .encode(explicit_key.verifying_key().to_bytes());

        // Corrupt JSON → None (activation must refuse, not guess a key).
        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, b"{ not json").unwrap();
        assert!(activation_pin_at(Some(&corrupt)).is_none());

        // Unreadable path (a directory) → None.
        assert!(activation_pin_at(Some(dir.path())).is_none());

        // No config file → the builtin fallback view. The constant can also
        // be an EMPTY string — the 4.3.26 train gate compiled with
        // OMTA_RELEASE_PUBKEY_B64="" exported, which option_env! surfaces as
        // Some(""). validate treats a blank builtin as "no trust anchor"
        // (nonempty), so the expected pin is None in that shape too.
        let missing = dir.path().join("missing.json");
        let builtin_effective = BUILTIN_OMTA_PUBKEY_B64.map(str::trim).filter(|v| !v.is_empty());
        match builtin_effective {
            Some(builtin) => {
                assert_eq!(activation_pin_at(Some(&missing)).as_deref(), Some(builtin))
            }
            None => assert_eq!(activation_pin_at(Some(&missing)), None),
        }

        // Explicitly stored pin survives the read (the field-report shape:
        // pin saved in settings, then download + switch).
        let stored = dir.path().join("stored.json");
        std::fs::write(
            &stored,
            serde_json::json!({ "omta_pinned_pubkey_b64": explicit_pin }).to_string(),
        )
        .unwrap();
        assert_eq!(
            activation_pin_at(Some(&stored)).as_deref(),
            Some(explicit_pin.as_str())
        );
    }

    // issue #16 W5-05: the origins a page-supplied catalog may be fetched
    // from follow what the user saved natively — a self-hosted mirror that
    // went through "apply default mirror" (omta manifest + omtn catalog)
    // stays usable by the download modal / SSH wizard.
    #[test]
    fn trusted_release_origins_follow_the_saved_sources() {
        // Fresh install: the official channels only (the derived default
        // omta/omtn channels live on github.com, already in the list).
        assert_eq!(
            trusted_release_origins_at(&serde_json::json!({})),
            vec![
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
        // A self-hosted mirror applied as the default mirror. The server root
        // on its own origin is NOT a source (codex round 3, see below).
        assert_eq!(
            trusted_release_origins_at(&serde_json::json!({
                "omta_manifest_url": "https://dist.example.test/omta-update.json",
                "omtn_update_catalog_url": "https://dist.example.test/metainfo.json",
                "web_base_url": "https://server.example.test/omt/",
            })),
            vec![
                "https://dist.example.test",
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
        // Plain-http sources are never release origins (the catalog fetch
        // is https-only anyway).
        assert_eq!(
            trusted_release_origins_at(&serde_json::json!({
                "omta_manifest_url": "http://127.0.0.1:8080/omta-update.json",
                "omta_allow_http": true,
            })),
            vec![
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
    }

    /// codex round 3: the FIRST server root is saved without a confirmation
    /// — onboarding input, or the page's legacy `localStorage.omt_server_url`
    /// migrated on first run — so the page alone decides it. Saving an API
    /// root does not authorize that host to provide install catalogs: only a
    /// confirmed omta / omtn source does.
    #[test]
    fn a_bare_server_root_is_not_a_release_source() {
        // The migration scenario: no native root yet, the page hands over
        // its old value; `onboarding_validate_server_url` writes it directly.
        let first_set = serde_json::json!({ "web_base_url": "https://first.example.test/omt/" });
        assert_eq!(
            trusted_release_origins_at(&first_set),
            vec![
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
        // … the legacy key shape too.
        assert_eq!(
            trusted_release_origins_at(&serde_json::json!({
                "server_url": "https://first.example.test/omt/",
            })),
            vec![
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
        // The same origin becomes a source once the user confirmed a mirror
        // there ("apply default mirror" → gated omta manifest + omtn catalog).
        assert_eq!(
            trusted_release_origins_at(&serde_json::json!({
                "web_base_url": "https://first.example.test/omt/",
                "omta_manifest_url": "https://first.example.test/dist/omta-update.json",
            })),
            vec![
                "https://first.example.test",
                "https://gh-proxy.com",
                "https://gitee.com",
                "https://github.com",
            ]
        );
        // And the rule built on it refuses the bare-root origin.
        let refused = installer::assert_page_catalog_url(
            &url::Url::parse("https://first.example.test/dist/metainfo.json").unwrap(),
            &trusted_release_origins_at(&first_set),
        )
        .unwrap_err();
        assert!(refused.starts_with("metainfo_url_untrusted_source: "), "{refused}");
    }
}

pub(crate) fn read_config() -> serde_json::Value {
    read_config_at(config_path().as_deref())
}

/// Path-parameterized variant for tests (temp store) and any future
/// multi-store caller — identical semantics to read_config.
pub(crate) fn read_config_at(store: Option<&std::path::Path>) -> serde_json::Value {
    store
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Object(Default::default()))
}

/// Bumped on every successful config write. Identity loading/unlocking
/// samples it around the file read → publish window: if it moved, the
/// config underneath the in-flight load changed and the caller retries
/// instead of caching a stale identity (issue #227, codex review).
pub(crate) fn config_write_generation() -> u64 {
    use std::sync::atomic::Ordering;
    CONFIG_WRITE_GEN.load(Ordering::Relaxed)
}

static CONFIG_WRITE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// #227 B1: the native-registered custom identity key — (path, confirmed
/// public key) — persisted by the confirm-gated apply step. Both values are
/// read together so a half-written entry can never resolve.
pub(crate) fn custom_identity_key_entry_for(profile_id: &str) -> Option<(String, String)> {
    custom_identity_key_entry_from_value(&read_config_for_profile(profile_id))
}

/// issue #16 (codex round 3): the path is kept byte-for-byte as it was
/// confirmed. A trailing space is a legal POSIX file-name character, and
/// trimming it here made the status probe report a DIFFERENT file than the
/// one the user had just approved (unavailable, or `identity_key_changed`).
/// Only a whitespace-only value counts as absent.
pub(crate) fn custom_identity_key_entry_from_value(
    cfg: &serde_json::Value,
) -> Option<(String, String)> {
    let path = cfg["identity_custom_key_path"]
        .as_str()
        .filter(|p| !p.trim().is_empty())?;
    let pubkey = cfg["identity_custom_key_pubkey"].as_str()?.trim();
    if pubkey.is_empty() {
        return None;
    }
    Some((path.to_string(), pubkey.to_string()))
}

fn read_web_base_url() -> Option<String> {
    let cfg = read_config();
    cfg["web_base_url"]
        .as_str()
        .or_else(|| cfg["server_url"].as_str())
        .map(str::to_string)
}

pub(crate) fn write_config(val: &serde_json::Value) -> Result<(), String> {
    write_config_at(config_path().as_deref(), val)
}

fn write_config_to(path: std::path::PathBuf, val: serde_json::Value) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let val = &val;
    let json = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        // r3-f (review omtn-p3d-r3 [P2]): create_dir_all gave every
        // component it mkdirs the DEFAULT mode (0777 & ~umask = 0755), so
        // the FIRST-CREATED config parent chain was world-readable until a
        // much later hardening pass. These components hold the config and
        // the key registry sidecars — request 0700 for each component THIS
        // call creates (recursive DirBuilder modes only what it mkdirs;
        // pre-existing parents stay untouched — tightening those is the
        // startup hardening's job for the leaf, and the ancestor-chain
        // trust question stays an owner follow-up, see the lane summary).
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(parent)
            .map_err(|e| e.to_string())?;
    }
    // Per-write temp name: a fixed .json.tmp let concurrent writers clobber
    // each other mid-write (and a crash left a truncated tmp to rename over
    // the real config on the next call).
    let temporary = path.with_extension(format!(
        "json.tmp.{}-{}",
        std::process::id(),
        CONFIG_WRITE_GEN.fetch_add(1, Ordering::Relaxed),
    ));
    let mut file = {
        let mut options = std::fs::OpenOptions::new();
        // issue #16 W5-07/W9-04 (r2): EXCLUSIVE create — the temp file never
        // reuses an existing inode. A leftover from a crashed older version
        // (possibly world-readable, possibly holding credentials in the
        // old format) cannot be adopted and its permissions cannot ride the
        // rename back into desktop.json; startup removes those leftovers
        // (harden_config_at_startup).
        options.write(true).create_new(true);
        // issue #16 W9-04: the temp file BECOMES desktop.json through the
        // rename below, so the mode it is created with is the config's mode
        // — the owner only, whatever the umask says. The file holds the
        // server root, the update channel and the key registry.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&temporary)
            .map_err(|e| e.to_string())?
    };
    std::io::Write::write_all(&mut file, json.as_bytes()).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    // Everything above can fail with the config unchanged — that error is
    // honest. Past this point the state IS committed:
    std::fs::rename(&temporary, &path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        // issue #16 W9-04 (r2): the directory-entry sync only buys
        // crash-durability for the rename we already did. Reporting it as
        // an error would tell the caller "not saved" while disk and (for
        // the proxy save path) the in-memory credentials say otherwise —
        // the page would offer a retry that saves identical data. Logged,
        // not fatal.
        if let Err(error) = std::fs::File::open(parent).and_then(|d| d.sync_all()) {
            tracing::warn!(%error, path = %path.display(), "config directory sync after rename failed — the new config is committed");
        }
    }
    Ok(())
}

/// issue #16 W9-04: a desktop.json written before the 0600 fix may still be
/// group- or world-readable — or carry stray owner bits. The file is
/// tightened to EXACTLY 0600 (the r2 rework; clearing only the group/other
/// bits left a 0700 file, which is still wrong for a credential-bearing
/// config). A missing file is fine (nothing to tighten); any other error is
/// reported, not fatal.
#[cfg(unix)]
fn tighten_config_file_permissions(path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    // r3 (review omtn-p3d): set_permissions FOLLOWS symlinks — chmod'ing
    // through a link would retighten some OTHER file. The config itself
    // being a symlink is refused, not followed (best-effort hardening
    // never reaches outside this name).
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "{} is a symlink; not tightening through it",
            path.display()
        ));
    }
    if metadata.permissions().mode() & 0o777 != 0o600 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn tighten_config_file_permissions(path: &std::path::Path) -> Result<(), String> {
    // Windows: the file inherits the user profile's ACL; there is no mode.
    let _ = path;
    Ok(())
}

/// The config directory (desktop.json's parent) must be owner-only — it
/// holds the file itself, the key registry sidecar files and (until the
/// step below removes them) temp copies. Best-effort like the file step.
#[cfg(unix)]
fn tighten_config_dir_permissions(path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    if !metadata.is_dir() {
        return Err(format!(
            "{} exists and is not a directory (symlink?)",
            path.display()
        ));
    }
    if metadata.uid() != current_uid() {
        return Err(format!(
            "{} is owned by uid {} (current uid {}) — not tightening",
            path.display(),
            metadata.uid(),
            current_uid()
        ));
    }
    if metadata.permissions().mode() & 0o777 != 0o700 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn tighten_config_dir_permissions(path: &std::path::Path) -> Result<(), String> {
    // Windows: no mode bits and no std owner check. The one property the
    // stale-temp sweep's gate needs here — "a real directory, not a symlink
    // or junction" — IS checkable: symlink_metadata does not follow links,
    // so a linked directory is refused instead of silently trusted. (The
    // sweep itself stays conservative on this platform: the liveness probe
    // reports every pid alive, so pid-scoped temps are kept, and the legacy
    // fixed name is kept too — nothing is deleted through a directory this
    // platform cannot fully vouch for.)
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "{} exists and is not a real directory (symlink or junction?)",
            path.display()
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// issue #16 W5-07 / W9-04 (r2/r3/r3-f): temp copies of the config an older
/// (or crashed) build left behind. The old name was a fixed
/// `desktop.json.tmp`; the current one is `desktop.json.tmp.<pid>-<gen>`.
/// Both shapes may hold credentials in the pre-W9-04 format, and before the
/// r2 rework the write path would even ADOPT an existing temp file
/// (permissions and all). Removing them at startup is the counterpart of
/// the exclusive-create temp in `write_config_to`.
///
/// r3 (review omtn-p3d): the sweep only touches OUR exact shapes (r2's
/// `starts_with("desktop.json.tmp")` deleted unrelated files like
/// `desktop.json.tmp.notes`), and it never deletes a LIVE writer's temp —
/// another omtn instance overlapping with this start, or our own write
/// racing ahead of us. Files only; best-effort.
///
/// r3-f (review omtn-p3d-r3 [P2]): the parser accepts ONLY the shapes this
/// shell's writer actually emits — canonical decimal pid and generation, no
/// leading zeros, no overflow. The old parser turned an overflowing pid
/// into `Some(None)`, indistinguishable from the legacy fixed name, and
/// then deleted an ordinary file shaped like ours without any liveness
/// check. And the legacy fixed name itself now stays: it carries no pid, so
/// it has NO liveness criterion — deleting it can break an older shell
/// writing right now, and keeping it costs nothing (the next config write
/// uses its own exclusive temp; the fixed name is inert).
fn remove_stale_config_temporaries(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(writer_pid) = config_temp_writer_pid(&name) else {
            continue; // not OUR pid-scoped shape (legacy fixed name included) — never touched
        };
        // A live writer's temp is IN USE: never delete it.
        if writer_pid == std::process::id() || pid_is_alive(writer_pid) {
            tracing::debug!(
                path = %entry.path().display(),
                "config temp belongs to a live writer; left alone"
            );
            continue;
        }
        // A directory with this name is left alone (never our temp file).
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::debug!(%error, path = %entry.path().display(), "stale config temp could not be removed");
            } else {
                tracing::info!(path = %entry.path().display(), "stale config temp removed");
            }
        }
    }
}

/// Which of OUR config-temp shapes is this, and which pid wrote it?
/// `Some(pid)` — the pid-scoped shape `desktop.json.tmp.<pid>-<gen>` with
/// BOTH fields canonical decimal (no leading zeros — a single `0` is the
/// writer's first generation — no signs, no digits beyond u32 for the pid):
/// exactly what `std::process::id()` and the atomic generation counter
/// format. `None` — everything else, INCLUDING the pre-W9-04 fixed name
/// `desktop.json.tmp` (no pid to probe → no liveness criterion → kept, see
/// [`remove_stale_config_temporaries`]): `desktop.json.tmp.notes`,
/// `desktop.json.tmp-notes`, leading-zero or overflow-size pids that never
/// matched a live writer, and other similar-but-different names are never
/// touched (r3, review omtn-p3d; r3-f, review omtn-p3d-r3).
fn config_temp_writer_pid(name: &str) -> Option<u32> {
    if name == "desktop.json.tmp" {
        return None;
    }
    let rest = name.strip_prefix("desktop.json.tmp.")?;
    let (pid, gen) = rest.split_once('-')?;
    // r3-g (review omtn-p3d-r4 [P2]): the generation is written from an
    // `AtomicU64`; a decimal string past `u64::MAX` cannot have come from
    // this writer. Shape alone used to accept it and the sweep then removed
    // a file the writer could not produce. Parse BOTH fields against the
    // writer's types — the pid is u32, the generation u64.
    if !canonical_decimal(pid) || !canonical_decimal(gen) {
        return None;
    }
    if gen.parse::<u64>().is_err() {
        return None;
    }
    pid.parse::<u32>().ok()
}

/// Canonical decimal: non-empty ASCII digits, no leading zero (a lone "0"
/// is canonical) — the ONLY number shape this shell's writers emit.
fn canonical_decimal(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'))
}

/// r3: `kill(pid, 0)` — signal 0 does nothing, the call only reports
/// whether the process exists. EPERM (alive, owned by someone else) counts
/// as alive: a live writer's temp is never deleted.
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    // SAFETY: kill(2) with signal 0 performs only the existence/permission
    // check — no signal is delivered.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0
        || (rc == -1 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied)
}

#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    // No portable liveness probe on Windows: conservatively treat every
    // pid-scoped temp as live (only the legacy fixed name is swept).
    // Deleting another instance's mid-write temp would break its save.
    true
}

/// Startup step (issue #16 W9-04), run before anything reads desktop.json:
/// (a) a config file older than the 0600 fix may be readable by other local
/// users — tighten it (and the directory) to the owner; (b) temp copies of
/// the config left by older/crashed builds are removed (they may hold
/// credentials in the pre-W9-04 format); (c) a saved proxy URL may still
/// carry its credentials in plaintext — move them into memory for this run
/// and rewrite the file without them. Best-effort throughout: nothing here
/// may keep the app from starting.
pub(crate) fn harden_config_at_startup(
    store: Option<&std::path::Path>,
    credentials: &proxy_config::ProxyCredentials,
) {
    let Some(path) = store else {
        return;
    };
    if let Some(parent) = path.parent() {
        // r3 (review omtn-p3d): the sweep runs ONLY in a directory we can
        // vouch for (a real, current-user-owned dir — the same conditions
        // `tighten_config_dir_permissions` just checked). Deleting files
        // through a symlinked or foreign-owned path is worse than leaving
        // stale temps behind. The FILE tightening below runs regardless —
        // an untrusted directory must not cost the file its 0600.
        if let Err(error) = tighten_config_dir_permissions(parent) {
            tracing::warn!(
                %error,
                path = %parent.display(),
                "config directory tightening failed; skipping the stale-temp sweep"
            );
        } else {
            remove_stale_config_temporaries(parent);
        }
    }
    if let Err(error) = tighten_config_file_permissions(path) {
        tracing::warn!(%error, path = %path.display(), "config file permission tightening failed");
    }
    match proxy_config::migrate_plaintext_proxy_credentials_with(store, credentials) {
        Ok(true) => {
            tracing::info!("proxy credentials moved out of desktop.json into memory")
        }
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, "proxy credentials could not be moved out of the file"),
    }
}

/// Path-parameterized variant of write_config (see read_config_at).
pub(crate) fn write_config_at(
    store: Option<&std::path::Path>,
    val: &serde_json::Value,
) -> Result<(), String> {
    let path = store.map(std::path::PathBuf::from).ok_or("no config dir")?;
    let value = val.clone();
    write_config_to(path, value)
}

fn write_web_base_url(url: &str) -> Result<(), String> {
    write_web_base_url_for(DEFAULT_PROFILE_ID, url)
}

fn write_web_base_url_for(profile_id: &str, url: &str) -> Result<(), String> {
    // Shared config-write transaction: a stale snapshot must not overwrite a
    // just-confirmed identity registration (codex review 2026-09-13).
    let _guard = omta_config_write_lock();
    let mut cfg = read_config_for_profile(profile_id);
    cfg["web_base_url"] = serde_json::Value::String(url.to_string());
    if let Some(obj) = cfg.as_object_mut() {
        obj.remove("server_url");
    }
    write_config_for_profile(profile_id, &cfg)
}

fn clear_legacy_default_web_base_url() -> Result<(), String> {
    let _guard = omta_config_write_lock();
    let mut cfg = read_config_for_profile(DEFAULT_PROFILE_ID);
    let Some(obj) = cfg.as_object_mut() else {
        return Ok(());
    };
    let removed_base = obj.remove("web_base_url").is_some();
    let removed_server = obj.remove("server_url").is_some();
    if removed_base || removed_server {
        write_config_for_profile(DEFAULT_PROFILE_ID, &cfg)?;
    }
    Ok(())
}

fn shell_profile_info(profile: &Profile) -> shell_config::ShellProfileInfo {
    let host = url::Url::parse(&profile.web_base_url)
        .ok()
        .and_then(|u| {
            let host = u.host_str()?.to_string();
            Some(match u.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .or_else(|| {
            profile.direct_device.as_ref().map(|device| {
                if device.has_direct_address() {
                    device.address.to_string()
                } else {
                    device
                        .tailscale
                        .as_ref()
                        .and_then(|ts| ts.derp_servers.first().map(|s| s.url.clone()))
                        .unwrap_or_else(|| device.address.to_string())
                }
            })
        })
        .unwrap_or_else(|| profile.web_base_url.clone());
    shell_config::ShellProfileInfo {
        id: profile.id.clone(),
        name: profile.name.clone(),
        color: profile.color.clone(),
        host,
        direct: profile.direct_device.as_ref().map(|device| shell_config::ShellDirectDevice {
            ws_url: device.ws_url(),
            device_id: device.device_id(),
            fingerprint: device.fingerprint.clone(),
            tailscale: device.tailscale.clone(),
        }),
    }
}

fn default_legacy_clear_flag_path() -> Option<std::path::PathBuf> {
    config_root_dir().map(|dir| dir.join("default-legacy-clear.pending"))
}

fn desktop_shell_init_script(profile: Option<&Profile>) -> String {
    let shell_info = serde_json::to_string(&shell_config::desktop_shell_info_for(
        profile.map(shell_profile_info),
    ))
    .expect("shell info json");
    let legacy_scrub = if profile.is_none() || profile.is_some_and(|p| p.id == DEFAULT_PROFILE_ID) {
        if default_legacy_clear_flag_path()
            .is_some_and(|p| p.exists() && std::fs::remove_file(&p).is_ok())
        {
            "try{localStorage.removeItem('omt_server_url');localStorage.removeItem('omt_jwt_token');}catch(_){}\n"
        } else {
            ""
        }
    } else {
        ""
    };
    let base = format!(
        r#"{legacy_scrub}window.__omtDesktopMode = true;
// Issue #18: sensitive native events are evaluated ONLY in the target
// WebView (never `AppHandle::emit_to`, which injects the payload script into
// every WebView that registered the event name). This dispatcher is installed
// for EVERY desktop business window, so an OLD omta bundle still receives
// events through the `event.listen` wrapper below.
if (!window.__omtNativeEventHandlers) {{
    Object.defineProperty(window, '__omtNativeEventHandlers', {{
        value: Object.create(null), configurable: true,
    }});
}}
window.__omtDispatchNativeEvent = function (eventName, payload) {{
    if (typeof eventName !== 'string') return;
    const handlers = window.__omtNativeEventHandlers[eventName];
    if (!handlers || handlers.length === 0) return;
    const event = {{ event: eventName, id: 0, payload: payload }};
    handlers.slice().forEach(function (handler) {{
        try {{ handler(event); }} catch (e) {{ console.error('omt native event handler failed:', eventName, e); }}
    }});
}};
window.__omtListenEvent = function (eventName, handler) {{
    if (typeof eventName !== 'string' || typeof handler !== 'function') return function () {{}};
    const map = window.__omtNativeEventHandlers;
    const handlers = map[eventName] || (map[eventName] = []);
    handlers.push(handler);
    // A registration can be unlistened exactly once: calling the old handle
    // again must not remove a NEW registration of the same function.
    let active = true;
    return function () {{
        if (!active) return;
        active = false;
        const index = handlers.indexOf(handler);
        if (index >= 0) handlers.splice(index, 1);
        // Only drop the table entry when it is still OUR array: a later
        // listen for the same name may have replaced it, and a stale
        // unlisten must not unregister the new subscription.
        if (handlers.length === 0 && map[eventName] === handlers) {{
            delete map[eventName];
        }}
    }};
}};
(function () {{
    // The Tauri API namespace objects are frozen module namespaces, so
    // assigning `event.listen` in place silently fails. Keep the ORIGINAL
    // `window.__TAURI__` object (plugins register non-enumerable properties
    // on it and must survive) and replace only its `event` property.
    function wrapTauri(value) {{
        try {{
            const ev = value && value.event;
            if (!ev || typeof ev.listen !== 'function' || ev.__omtListenPatched) return value;
            if (typeof window.__omtListenEvent !== 'function') return value;
            const orig = ev.listen.bind(ev);
            // `event` is a frozen namespace: copy its VALUES (not
            // descriptors) into a plain object before overriding `listen`.
            const eventObj = Object.assign({{}}, ev);
            const wrappedListen = function (name, handler, options) {{
                const unNative = window.__omtListenEvent(name, handler);
                let pending;
                try {{
                    pending = orig(name, handler, options);
                }} catch (e) {{
                    unNative();
                    throw e;
                }}
                if (pending && typeof pending.then === 'function') {{
                    return pending.then(function (un) {{
                        return function () {{ unNative(); if (typeof un === 'function') un(); }};
                    }}, function (e) {{ unNative(); throw e; }});
                }}
                const un = pending;
                return function () {{ unNative(); if (typeof un === 'function') un(); }};
            }};
            Object.defineProperty(eventObj, '__omtListenPatched', {{ configurable: true, value: true }});
            Object.defineProperty(eventObj, 'listen', {{
                configurable: true, writable: true, value: wrappedListen,
            }});
            const desc = Object.getOwnPropertyDescriptor(value, 'event');
            if (desc && desc.writable) {{
                value.event = eventObj;
                return value;
            }}
            try {{
                Object.defineProperty(value, 'event', {{
                    configurable: true, writable: true, value: eventObj,
                }});
                return value;
            }} catch (_2) {{}}
            // Last resort: clone every own property (including
            // non-enumerable plugin entries and symbols) instead of the
            // enumerable-only Object.assign.
            const tauriObj = Object.create(Object.getPrototypeOf(value));
            Reflect.ownKeys(value).forEach(function (key) {{
                // `event` is replaced below; copying its (possibly
                // non-configurable) descriptor would make that throw.
                if (key === 'event') return;
                const d = Object.getOwnPropertyDescriptor(value, key);
                if (d) Object.defineProperty(tauriObj, key, d);
            }});
            Object.defineProperty(tauriObj, 'event', {{
                configurable: true, writable: true, value: eventObj,
            }});
            return tauriObj;
        }} catch (_) {{
            return value;
        }}
    }}
    if (window.__TAURI__) {{
        try {{ window.__TAURI__ = wrapTauri(window.__TAURI__); }} catch (_) {{}}
    }} else {{
        try {{
            Object.defineProperty(window, '__TAURI__', {{
                configurable: true,
                get: function () {{ return undefined; }},
                set: function (value) {{
                    Object.defineProperty(window, '__TAURI__', {{
                        configurable: true, writable: true, value: wrapTauri(value),
                    }});
                }},
            }});
        }} catch (_) {{}}
    }}
}})();
// Lazy: on Linux WebKitGTK the Tauri core (and its IPC transport — see the
// "IPC custom protocol failed … postMessage" console line) can settle AFTER
// this document-start script, so a one-shot binding would snapshot null and
// every later __OMT_SHELL_INVOKE__ consumer (p2p driver, identity compat)
// would see a dead bridge forever. Resolve on first access instead.
Object.defineProperty(window, '__OMT_SHELL_INVOKE__', {{
    configurable: true,
    get() {{
        const t = window.__TAURI__;
        const invoke = (t && t.core && typeof t.core.invoke === 'function')
            ? t.core.invoke.bind(t.core) : null;
        if (invoke) {{
            Object.defineProperty(window, '__OMT_SHELL_INVOKE__', {{
                configurable: true, writable: true, value: invoke,
            }});
        }}
        return invoke;
    }},
}});
window.__OMT_SHELL__ = {shell_info};
window.__omtPatchDesktopIdentityCompat = function(target) {{
    const shell = window.__OMT_SHELL__ || {{}};
    const invoke = window.__OMT_SHELL_INVOKE__;
    if (!target || typeof target !== 'object' || shell.desktop_shell !== true || typeof invoke !== 'function') {{
        return target;
    }}
    if (target.__omtDesktopIdentityCompatPatched === true) {{
        return target;
    }}
    Object.defineProperty(target, '__omtDesktopIdentityCompatPatched', {{
        value: true,
        configurable: true,
    }});
    target._nativeIdentityBridge = true;
    target._cryptoReady = true;
    if (typeof target._hostInvoke !== 'function') {{
        target._hostInvoke = invoke;
    }}
    if (typeof target._shellInvoke !== 'function') {{
        target._shellInvoke = function() {{
            return window.__OMT_SHELL_INVOKE__ || null;
        }};
    }}
    Object.defineProperty(target, 'cryptoReady', {{
        configurable: true,
        get: function() {{
            return typeof window.__OMT_SHELL_INVOKE__ === 'function';
        }},
    }});
    if (
        typeof target._signWithIdentity !== 'function'
        || (target._signWithIdentity.toString().indexOf('sign_with_identity') === -1
            && target._signWithIdentity.__omtShellOwned !== true)
    ) {{
        target._signWithIdentity = async function(data, keyRef) {{
            const invokeFn = typeof this._shellInvoke === 'function'
                ? this._shellInvoke()
                : (window.__OMT_SHELL_INVOKE__ || null);
            if (typeof invokeFn !== 'function') {{
                throw new Error('native identity bridge unavailable');
            }}
            const payload = Array.from(data instanceof Uint8Array ? data : new Uint8Array(data));
            // gitea#5 B2-a: forward the operation snapshot (scope / deviceId /
            // keyId / bindingVersion) UNTOUCHED — native validates it against
            // the binding table and refuses stale snapshots. Contract §2
            // regression item: the polyfill must pass new parameters through,
            // never drop them.
            const params = (keyRef && typeof keyRef === 'object')
                ? {{ data: payload, keyRef: keyRef }}
                : {{ data: payload }};
            const result = await invokeFn('sign_with_identity', params);
            return new Uint8Array(result);
        }};
        target._signWithIdentity.__omtShellOwned = true;
    }}
    // The pubkey reader is replaced EVEN when the page ships its own: real
    // old omta bundles implement it natively but swallow every error into
    // `return null` (the v1.1 §6 finding) — the page then pretends the
    // identity is absent and silently re-pairs with another key. Only a
    // shell-owned implementation (marker below) is left alone.
    // Unlock-prompt coordination (gitea#5 r1 F9): concurrent flows needing
    // the SAME key share ONE typing interaction; different keys queue.
    // Requests keep their own requestId / unlock submission — only the
    // passphrase typing is shared or serialized.
    if (!target.__omtPromptCoordinator) {{
        target.__omtPromptCoordinator = (function() {{
            let chain = Promise.resolve();
            const active = new Map();
            const run = function(key, fn) {{
                const existing = active.get(key);
                if (existing) return existing;
                const p = chain.then(fn);
                active.set(key, p);
                const done = function() {{
                    if (active.get(key) === p) active.delete(key);
                }};
                p.then(done, done);
                chain = p.then(function() {{}}, function() {{}});
                return p;
            }};
            return {{ run: run }};
        }})();
    }}
    if (
        typeof target._getIdentityPublicKeySSH !== 'function'
        || target._getIdentityPublicKeySSH.__omtShellOwned !== true
    ) {{
        target._getIdentityPublicKeySSH = async function(arg, actionCtx) {{
            const invokeFn = typeof this._shellInvoke === 'function'
                ? this._shellInvoke()
                : (window.__OMT_SHELL_INVOKE__ || null);
            if (typeof invokeFn !== 'function') {{
                return null;
            }}
            // One parameter slot, two eras: a B2-a operation snapshot carries
            // binding-context fields (scope / deviceId / global); the legacy
            // actionCtx object (e.g. {{ key: 'unlock_identity_action_rename' }})
            // must NOT be mistaken for one — it is NOT forwarded to native.
            const isKeyRef = !!arg && typeof arg === 'object'
                && ('scope' in arg || 'deviceId' in arg || 'global' in arg);
            // One id per read/prompt flow: the failed load pins ITS file to
            // THIS id, the unlock and the cancel release exactly it — two
            // concurrent prompts can never re-target each other's file
            // (codex round 7, finding 1).
            const requestId = (crypto && crypto.randomUUID)
                ? crypto.randomUUID()
                : 'rid-' + Date.now() + '-' + Math.random().toString(36).slice(2);
            try {{
                const params = isKeyRef ? {{ keyRef: arg, requestId }} : {{ requestId }};
                return await invokeFn('get_identity_pubkey_ssh', params);
            }} catch (e) {{
                const errMsg = typeof e === 'string'
                    ? e
                    : (e && typeof e.message === 'string' ? e.message : '');
                if (errMsg.indexOf('passphrase') !== -1 || errMsg === 'passphrase_required') {{
                    // Same interaction as the pre-B2-a patch: re-prompt on an
                    // EMPTY or WRONG passphrase instead of failing the whole
                    // read after one attempt.
                    const title = typeof this.t === 'function' ? this.t('ssh_key_passphrase') : 'SSH Key Passphrase';
                    const prompt = typeof this.t === 'function' ? this.t('ssh_key_passphrase_prompt') : 'Enter passphrase for SSH key:';
                    // A legacy actionCtx (non-keyRef arg) carries an i18n
                    // key describing WHY the unlock was asked — keep it in
                    // the prompt instead of dropping it (round 3, F8).
                    const hintSrc = (!isKeyRef && arg && typeof arg.key === 'string')
                        ? arg.key
                        : (actionCtx && typeof actionCtx.key === 'string' ? actionCtx.key : '');
                    // archive#31: budget-suspension hook rides the same
                    // legacy actionCtx slot as the hint key — it never
                    // reaches native (isKeyRef snapshots are untouched).
                    const userWait = (!isKeyRef && arg && typeof arg.onUserWait === 'function')
                        ? arg.onUserWait
                        : (actionCtx && typeof actionCtx.onUserWait === 'function'
                            ? actionCtx.onUserWait : null);
                    const actionHint = hintSrc
                        ? (typeof this.t === 'function' ? this.t(hintSrc) : hintSrc)
                        : '';
                    const fullPrompt = actionHint ? prompt + '\n' + actionHint : prompt;
                    // Typing goes through the coordinator: same key shares
                    // one prompt, different keys queue behind each other.
                    const profileScope = isKeyRef && arg.profileId ? arg.profileId + ':' : '';
                    const coordKey = profileScope + ((isKeyRef && arg && typeof arg.keyId === 'string' && arg.keyId)
                        ? arg.keyId
                        : 'default');
                    // R2-7: the prompt must say WHICH key it unlocks —
                    // best-effort fingerprint (+ path) from the request's
                    // own pinned context; empty when native can't tell.
                    let keyDesc = '';
                    if (isKeyRef) {{
                        try {{
                            const fp = await invokeFn('get_identity_fingerprint', {{ keyRef: arg }});
                            if (fp) keyDesc = String(fp);
                        }} catch (_) {{}}
                        try {{
                            const info = await invokeFn('get_identity_key_info', {{ keyRef: arg }});
                            if (info && info.path) keyDesc = keyDesc ? keyDesc + ' · ' + info.path : String(info.path);
                        }} catch (_) {{}}
                    }}
                    const askPassphrase = async function(hint) {{
                        // Empty input keeps asking (never submitted to
                        // native) — same rule as the pre-B2-a patch.
                        // archive#31: the passphrase dialog is a user wait —
                        // callers may suspend their connect budget via
                        // actionCtx.onUserWait (new omta passes it; old omta
                        // and other callers see no change).
                        for (;;) {{
                            const body = fullPrompt
                                + (keyDesc ? '\n' + keyDesc : '')
                                + (hint ? '\n' + hint : '');
                            const stopPromptWait = userWait
                                ? userWait('identity-unlock') : null;
                            let entered;
                            try {{
                                entered = (typeof this.showPrompt === 'function')
                                    ? await this.showPrompt(title, body, {{ type: 'password' }})
                                    : null;
                            }} finally {{
                                // codex review F5: never leak the wait token
                                // when showPrompt throws/rejects.
                                stopPromptWait?.();
                            }}
                            if (entered === null) return null;
                            if (entered === '') continue;
                            return entered;
                        }}
                    }}.bind(this);
                    const cancelThis = function() {{
                        // Tombstone THIS request's pin so a late submit
                        // is refused instead of re-detecting another
                        // file (best effort; round 7 finding 1).
                        try {{
                            invokeFn('identity_unlock_cancel', isKeyRef ? {{ requestId, keyRef: arg }} : {{ requestId }});
                        }} catch (_) {{}}
                    }};
                    let passphrase = null;
                    // archive#31: queueing behind another key's prompt and
                    // sharing this key's in-flight prompt are both waits for
                    // a human — suspend the budget for the coordinator run.
                    const stopCoordWait = userWait ? userWait('identity-unlock') : null;
                    try {{
                        passphrase = await (this.__omtPromptCoordinator
                            ? this.__omtPromptCoordinator.run(coordKey, function() {{ return askPassphrase(''); }})
                            : askPassphrase(''));
                    }} catch (pe) {{
                        cancelThis();
                        throw pe;
                    }} finally {{
                        stopCoordWait?.();
                    }}
                    if (passphrase === null) {{
                        cancelThis();
                        const cancelErr = new Error('cancelled');
                        cancelErr.name = 'IdentityUnlockError';
                        cancelErr.code = 'cancelled';
                        throw cancelErr;
                    }}
                    // R2-6: every prompt the user answers MUST be submitted.
                    // Wrong-passphrase attempts are capped at 3 SUBMISSIONS;
                    // the re-ask happens only while a retry is still allowed.
                    let wrongSubmissions = 0;
                    for (;;) {{
                        // Forward the snapshot so the unlock validates the same
                        // binding the caller saw (gitea#5 B2-a), plus the
                        // request id that owns this prompt's pinned file.
                        const unlockParams = isKeyRef
                            ? {{ passphrase, keyRef: arg, requestId }}
                            : {{ passphrase, requestId }};
                        try {{
                            return await invokeFn('unlock_identity', unlockParams);
                        }} catch (ue) {{
                            const uMsg = typeof ue === 'string'
                                ? ue
                                : (ue && typeof ue.message === 'string' ? ue.message : '');
                            if (uMsg === 'passphrase_invalid' || uMsg === 'passphrase_required') {{
                                wrongSubmissions += 1;
                                if (wrongSubmissions >= 3) {{
                                    cancelThis();
                                    throw new Error('passphrase_invalid');
                                }}
                                // Wrong passphrase: re-ask through the
                                // coordinator (a retry merges with any other
                                // waiter on the same key). NO cancel here —
                                // the request must stay live for the retry's
                                // unlock to hit its record (tombstone would
                                // refuse it).
                                const stopReaskWait = userWait ? userWait('identity-unlock') : null;
                                try {{
                                    passphrase = await (this.__omtPromptCoordinator
                                        ? this.__omtPromptCoordinator.run(coordKey, function() {{ return askPassphrase('wrong passphrase'); }})
                                        : askPassphrase('wrong passphrase'));
                                }} catch (pe2) {{
                                    cancelThis();
                                    throw pe2;
                                }} finally {{
                                    stopReaskWait?.();
                                }}
                                if (passphrase === null) {{
                                    cancelThis();
                                    const cancelErr2 = new Error('cancelled');
                                    cancelErr2.name = 'IdentityUnlockError';
                                    cancelErr2.code = 'cancelled';
                                    throw cancelErr2;
                                }}
                                continue;
                            }}
                            // Non-passphrase unlock failures end the request
                            // too — no lingering record (round 9, finding 4).
                            cancelThis();
                            throw new Error(uMsg || 'identity key unavailable');
                        }}
                    }}
                }}
                if (errMsg.indexOf('identity_context_required') !== -1) {{
                    // Readable recovery entry (contract §2): the page is older
                    // than a per-device binding — say so, then KEEP the error
                    // code: `null` would read as "no identity" and a legacy
                    // page would silently re-pair with another key.
                    const msg = 'This page is older than a per-device key binding on this device. Reload or update the app page (omta), then retry.';
                    const title = typeof this.t === 'function' ? this.t('error_title') : 'Error';
                    if (typeof this.showMessage === 'function') {{
                        // omta's showMessage is (title, message, type).
                        this.showMessage(title, msg, 'error');
                    }} else {{
                        console.warn('[omtn] ' + msg);
                    }}
                    throw new Error(errMsg);
                }}
                // Other native identity errors (identity_key_changed,
                // key_file_unavailable/invalid, …) surface to the page —
                // never silently converted to "no identity". This request
                // is over either way.
                try {{
                    invokeFn('identity_unlock_cancel', isKeyRef ? {{ requestId, keyRef: arg }} : {{ requestId }});
                }} catch (_) {{}}
                throw new Error(errMsg || 'identity key unavailable');
            }}
        }};
        target._getIdentityPublicKeySSH.__omtShellOwned = true;
    }}
    if (
        typeof target._loginSuccess === 'function'
        && target._loginSuccess.toString().indexOf('_nativeIdentityBridge') === -1
    ) {{
        const originalLoginSuccess = target._loginSuccess.bind(target);
        target._loginSuccess = async function() {{
            if (this._nativeIdentityBridge) {{
                this._cryptoReady = true;
                const loginView = document.getElementById('loginView');
                if (loginView) {{
                    loginView.style.display = 'none';
                }}
                if (typeof this.showTerminal === 'function') {{
                    this.showTerminal();
                    return;
                }}
            }}
            return originalLoginSuccess();
        }};
    }}
    return target;
}};
(function() {{
    const shell = window.__OMT_SHELL__ || {{}};
    if (shell.desktop_shell !== true) {{
        return;
    }}
    let currentApp = typeof window.app === 'undefined' ? undefined : window.app;
    // document.open() in the loader removes window listeners. Register on
    // the real document when the entry exposes its app, including on reload.
    const keepFullscreen = function(event) {{
        if (window.__omtMacFullscreen && event.key === 'Escape' && !event.isComposing
            && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey
            && !document.fullscreenElement && !document.querySelector('dialog[open]')) {{
            // WKWebView can return an unhandled key to AppKit. Leave the
            // event visible to terminal and popup handlers.
            event.preventDefault();
        }}
    }};
    const patchTarget = function(target) {{
        if (shell.platform === 'macos') window.addEventListener('keydown', keepFullscreen);
        return window.__omtPatchDesktopIdentityCompat(target);
    }};
    Object.defineProperty(window, 'app', {{
        configurable: true,
        enumerable: true,
        get: function() {{
            return currentApp;
        }},
        set: function(value) {{
            currentApp = patchTarget(value);
        }},
    }});
    if (typeof currentApp !== 'undefined') {{
        window.app = currentApp;
    }}
}})();
window.addEventListener('keydown', function(event) {{
    const shell = window.__OMT_SHELL__ || {{}};
    if (shell.platform === 'macos'
        && event.metaKey
        && !event.ctrlKey
        && !event.altKey
        && String(event.key || '').toLowerCase() === 'r') {{
        // Unconditional: the cancel path must never let WKWebView's default
        // reload slip past the confirm dialog.
        event.preventDefault();
        event.stopPropagation();
        // Newer omta takes ownership of the reload (confirm dialog about
        // losing in-page session state first). Old embedded bundles have no
        // handler — reload directly, exactly like before.
        if (typeof window.__omtHandleShellReload === 'function'
            && window.__omtHandleShellReload() === true) {{
            return;
        }}
        window.location.reload();
    }}
}}, true);"#
    );
    // issue #16 W5-11: the paste-gesture gate for clipboard_read_image is
    // appended as its own block (clipboard.rs owns the text) — the block
    // above stays untouched. The script carries NO secret: it only reports
    // trusted paste keystrokes to the native gate.
    format!(
        "{}{}{}",
        base,
        clipboard::paste_gate_init_script(),
        external_link_takeover_script()
    )
}

/// issue #16 W5-06 (r2/r3): the page no longer holds any shell-plugin
/// permission, so the plugin's own target=_blank click interceptor is dead
/// (its IPC is refused) — THIS capture-phase listener is the external-link
/// path. It fires before the plugin's body-level bubble listener and takes
/// http/https _blank anchors to the native `open_external_url`, which
/// parses with `url::Url` and normalizes before opening: the page's input
/// and the shell command's input are finally the SAME surface (the review's
/// split — the plugin regex accepted `https://[bad` while the native parser
/// rejected it, and vice versa for `HTTPS://EXAMPLE.test/` — is gone
/// because only one surface remains). `mailto:` / `tel:` stay dead (owner
/// decision pending), and a plain in-page link is left to the browser.
///
/// The loader's document rewrite (`document.open/write/close`) clears every
/// listener on `window` and `document` while the `window` object survives
/// and initialization scripts re-run — r2's `__omtExternalLinkTakeover`
/// early return kept the window marker but stranded the listener: after
/// the rewrite a normal HTTPS `_blank` click only reached the revoked
/// plugin entry (measured in the review's WebKitGTK rig). So the
/// registration below is deliberate on EVERY injection (once per document
/// by construction); the per-EVENT marker keeps a hypothetical double
/// registration from double-opening one link.
fn external_link_takeover_script() -> &'static str {
    r#"
;(function() {
    window.addEventListener('click', function(event) {
        if (event.__omtExternalLinkTaken) return;
        try { Object.defineProperty(event, '__omtExternalLinkTaken', { value: true }); } catch (_) {}
        if (event.defaultPrevented) return;
        var node = event.target;
        for (; node && node.matches; node = node.parentElement) {
            if (!node.matches('a')) continue;
            var href = String(node.href || '');
            if (!/^https?:\/\//i.test(href) || node.target !== '_blank') return;
            // Ours: the shell opener decides, not whatever listens after us.
            event.preventDefault();
            event.stopPropagation();
            var tauri = window.__TAURI__;
            var invoke = (tauri && tauri.core && typeof tauri.core.invoke === 'function')
                ? tauri.core.invoke : null;
            if (invoke) {
                invoke('open_external_url', { url: href }).catch(function() {});
            }
            return;
        }
    }, true);
})();
"#
}

#[cfg(windows)]
fn configure_windows_webview(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3;
    use windows_core::Interface;

    let _ = window.with_webview(|webview| unsafe {
        if let Ok(core) = webview.controller().CoreWebView2() {
            if let Ok(settings) = core.Settings() {
                if let Ok(settings3) = settings.cast::<ICoreWebView2Settings3>() {
                    let _ = settings3.SetAreBrowserAcceleratorKeysEnabled(false);
                }
            }
        }
    });
}

#[cfg(not(windows))]
fn configure_windows_webview(_window: &tauri::WebviewWindow) {}

fn resolve_saved_web_base_url_for(profile_id: &str) -> Result<Option<String>, String> {
    let cfg = read_config_for_profile(profile_id);
    let Some(saved) = cfg["web_base_url"]
        .as_str()
        .or_else(|| cfg["server_url"].as_str())
        .map(str::to_string)
    else {
        return Ok(None);
    };
    match shell_config::normalize_web_base_url(&saved, cfg!(debug_assertions)) {
        // Pure read: persisting the normalized URL here made every boot-time
        // read a read-modify-write cycle, and concurrent boot commands raced
        // on the shared .json.tmp — a corrupted desktop.json then looked like
        // "sometimes stuck on onboarding". Normalized URLs are persisted by
        // onboarding_validate_server_url instead.
        Ok(validated) => Ok(Some(validated)),
        Err(e) => {
            // A silently-swallowed None left onboarding idle on a prefilled
            // form with the cause nowhere to be seen.
            tracing::warn!("saved web_base_url failed normalization: {e}");
            Ok(None)
        }
    }
}

fn oauth_navigation_action(
    nav_url: &url::Url,
    expected_callback: &url::Url,
    expected_state: &str,
    authorization_origin: &str,
) -> OAuthNavigationAction {
    let host = nav_url.host_str().unwrap_or("");
    let is_expected_callback = is_exact_oauth_callback(nav_url, expected_callback);
    if is_expected_callback {
        let state = nav_url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        if state != expected_state {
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
        let message = nav_url
            .query_pairs()
            .find(|(key, _)| key == "error_description")
            .map(|(_, value)| value.into_owned());
        if code.as_ref().is_some_and(|value| value.len() > 4096)
            || error.as_ref().is_some_and(|value| value.len() > 256)
            || message.as_ref().is_some_and(|value| value.len() > 1024)
            || (code.is_none() && error.is_none())
        {
            return OAuthNavigationAction::Block;
        }
        return OAuthNavigationAction::Callback {
            code,
            state,
            error,
            message,
        };
    }
    if nav_url.origin().ascii_serialization() == authorization_origin
        || host.ends_with(".feishu.cn")
        || host.ends_with(".larkoffice.com")
        || host.ends_with(".larksuite.com")
        || host.ends_with(".google.com")
        || host.ends_with(".github.com")
        || host == "github.com"
        || host == "accounts.google.com"
        || host.ends_with(".microsoftonline.com")
        || host.ends_with(".live.com")
        // Feishu's passport SSO hops through Doubao (same company) on some
        // locales. Blocking that hop leaves the QR login page alive but the
        // authorization bounces back to the login page instead of the
        // callback, so the exact host the flow uses must be reachable.
        || host == "accounts.doubao.com"
        // Defense-in-depth allowlist entry; the frontend navigation itself
        // already matches the provider's authorization_origin.
        || host == "login.dingtalk.com"
    {
        return OAuthNavigationAction::Allow;
    }

    OAuthNavigationAction::Block
}

fn is_exact_oauth_callback(nav_url: &url::Url, expected_callback: &url::Url) -> bool {
    nav_url.scheme() == expected_callback.scheme()
        && nav_url.host_str() == expected_callback.host_str()
        && nav_url.port_or_known_default() == expected_callback.port_or_known_default()
        && nav_url.path() == expected_callback.path()
}

/// True when `candidate` is at or below `base`'s API mount. Same-origin is
/// not enough when two profiles share a host but live under different
/// paths: a callback or WebSocket path outside this mount belongs to a
/// different omts profile (issue #18 review P1-8).
fn url_under_mount(candidate: &url::Url, base: &url::Url) -> bool {
    let base_path = if base.path().ends_with('/') {
        base.path().to_string()
    } else {
        format!("{}/", base.path())
    };
    candidate.path() == base_path.trim_end_matches('/') || candidate.path().starts_with(&base_path)
}

#[cfg(any(windows, test))]
fn oauth_callback_resource_filter() -> &'static str {
    "*"
}

#[cfg(windows)]
async fn configure_windows_oauth_callback_filter(
    window: &tauri::WebviewWindow,
    app: tauri::AppHandle,
    expected_callback: url::Url,
    expected_state: String,
    authorization_origin: String,
    caller_label: String,
    oauth_label: String,
) -> Result<(), String> {
    use webview2_com::{
        take_pwstr,
        Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_2, ICoreWebView2_3, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        },
        WebResourceRequestedEventHandler,
    };
    use windows_core::{Interface, HSTRING, PWSTR};

    let callback_dir = if expected_callback.host_str() == Some("tauri.localhost") {
        None
    } else {
        let path = std::env::temp_dir().join("omt-oauth-callback");
        std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Some(path)
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |webview| {
            let result = (|| unsafe {
                let core = webview.controller().CoreWebView2()?;
                let core2: ICoreWebView2_2 = core.cast()?;
                let environment = core2.Environment()?;
                if let Some(callback_dir) = callback_dir {
                    let core3: ICoreWebView2_3 = core.cast()?;
                    let host = HSTRING::from(expected_callback.host_str().unwrap_or_default());
                    let folder = HSTRING::from(callback_dir.to_string_lossy().as_ref());
                    core3.SetVirtualHostNameToFolderMapping(
                        &host,
                        &folder,
                        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
                    )?;
                }
                let filter = HSTRING::from(oauth_callback_resource_filter());
                core.AddWebResourceRequestedFilter(&filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;

                let callback = expected_callback.clone();
                let callback_app = app.clone();
                let callback_caller = caller_label.clone();
                let callback_oauth_label = oauth_label.clone();
                let mut token = 0;
                core.add_WebResourceRequested(
                    &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else {
                            return Ok(());
                        };
                        let request = args.Request()?;
                        let mut raw_uri = PWSTR::null();
                        request.Uri(&mut raw_uri)?;
                        let uri = take_pwstr(raw_uri);
                        let Ok(uri) = url::Url::parse(&uri) else {
                            return Ok(());
                        };
                        if !is_exact_oauth_callback(&uri, &callback) {
                            return Ok(());
                        }

                        let reason = HSTRING::from("No Content");
                        let headers = HSTRING::from("Cache-Control: no-store\r\n");
                        let response =
                            environment.CreateWebResourceResponse(None, 204, &reason, &headers)?;
                        args.SetResponse(&response)?;
                        match oauth_navigation_action(
                            &uri,
                            &callback,
                            &expected_state,
                            &authorization_origin,
                        ) {
                            OAuthNavigationAction::Callback {
                                code,
                                state,
                                error,
                                message,
                            } => {
                                let payload = OAuthCallbackPayload {
                                    code,
                                    state,
                                    error,
                                    message,
                                };
                                crate::emit_to_window(
                                    &callback_app,
                                    callback_caller.as_str(),
                                    "oauth-callback",
                                    payload,
                                );
                            }
                            OAuthNavigationAction::Allow | OAuthNavigationAction::Block => {
                                crate::emit_to_window(
                                    &callback_app,
                                    callback_caller.as_str(),
                                    "oauth-error",
                                    serde_json::json!({
                                        "message": "OAuth callback was rejected",
                                    }),
                                );
                            }
                        }
                        if let Some(window) = callback_app.get_webview_window(&callback_oauth_label)
                        {
                            let _ = window.close();
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
                Ok::<(), windows_core::Error>(())
            })()
            .map_err(|error| error.to_string());
            let _ = sender.send(result);
        })
        .map_err(|error| error.to_string())?;
    receiver
        .await
        .map_err(|_| "failed to configure OAuth callback interception".to_string())?
}

#[cfg(not(windows))]
async fn configure_windows_oauth_callback_filter(
    _window: &tauri::WebviewWindow,
    _app: tauri::AppHandle,
    _expected_callback: url::Url,
    _expected_state: String,
    _authorization_origin: String,
    _caller_label: String,
    _oauth_label: String,
) -> Result<(), String> {
    Ok(())
}

/// Issue #18 §6.2: role × entry. The ACL already limits which COMMANDS a
/// window may call, but a business page could still ask the loader for a
/// native surface's page (or vice versa). Keep the document set and the
/// command set aligned.
/// Exact capability handshake (issue #18 invariant 3): the served document
/// must carry `<meta name="omt-omta-caps" content="... multi-profile-v1 ...">`.
/// A bare substring match would let an old page's body text — or a comment —
/// stand in for the declaration.
fn entry_allowed_for_window(label: &str, entry: &str) -> bool {
    if label == "sensitive-confirm" {
        return entry == "native-confirm.html";
    }
    if label == "ssh-creds" {
        return entry == "native-ssh-creds.html";
    }
    if matches!(label, "profile-switcher" | "profile-admin-picker") {
        return entry == "profile-switcher.html";
    }
    if label.starts_with("oauth") {
        // The OAuth popup normally renders the IdP page; the local callback
        // entry is allowed only here (it has no app ACL on that window).
        return entry == "oauth-callback.html";
    }
    if label.starts_with("admin") {
        return matches!(entry, "admin.html" | "trusted-devices.html" | "index.html");
    }
    if label == "main" || label.starts_with("terminal-") {
        return matches!(
            entry,
            "terminal.html" | "onboarding.html" | "index.html" | "trusted-devices.html"
        );
    }
    false
}

fn embedded_omta_entry(entry: &str) -> Result<&'static str, String> {
    match entry {
        "admin.html" => Ok(include_str!("../../../web/static/admin.html")),
        "index.html" => Ok(include_str!("../../../web/static/index.html")),
        "native-confirm.html" => Ok(include_str!("../../../web/static/native-confirm.html")),
        "native-ssh-creds.html" => Ok(include_str!("../../../web/static/native-ssh-creds.html")),
        "oauth-callback.html" => Ok(include_str!("../../../web/static/oauth-callback.html")),
        "terminal.html" => Ok(include_str!("../../../web/static/terminal.html")),
        "onboarding.html" => Ok(include_str!("../../../web/static/onboarding.html")),
        "profile-switcher.html" => Ok(include_str!("../../../web/static/profile-switcher.html")),
        "trusted-devices.html" => Ok(include_str!("../../../web/static/trusted-devices.html")),
        _ => Err(format!("omta entry is not allowed: {entry}")),
    }
}

#[tauri::command]
fn omta_load_entry(
    app: tauri::AppHandle,
    // Injected by tauri (never sent by the page): the WebView asking for the
    // entry. Its label is the ledger reporter, so a health check can only be
    // committed by the window the activated page was actually served to.
    window: tauri::WebviewWindow,
    entry: String,
) -> Result<String, String> {
    if !entry_allowed_for_window(window.label(), &entry) {
        return Err(format!(
            "omta entry {entry} is not available in window {}",
            window.label()
        ));
    }
    if entry == "terminal.html" {
        omtn_remote_debug::page_replaced(window.label());
    }
    let fallback = embedded_omta_entry(&entry)?;
    let reporter = window.label().to_string();
    tracing::debug!(entry, reporter, "omtn: omta_load_entry requested");
    if omtn_shell::is_shell_owned_entry(&entry) {
        // Keep the privileged pages on the signed, embedded copy and out
        // of the OTA readiness ledger.
        return Ok(fallback.to_string());
    }

    let (mut html, mut served) = if cfg!(feature = "app-store") {
        (fallback.to_string(), None)
    } else {
        let runtime = app.state::<omtn_shell::OmtaRuntime>();
        let app_data_dir = app.path().app_data_dir().map_err(|error| error.to_string())?;
        // Stamp the load BEFORE the read: only the WebView's latest load may
        // publish its evidence, so a read that finishes after a newer load began
        // (a navigation/reload raced the read) cannot overwrite that newer load's
        // record (codex round-4).
        let load = runtime.begin_omta_load(&reporter);
        // Capture the window BEFORE the read: a page read out of an older window
        // is that window's evidence, never a newer activation's (a hot swap can
        // open a window while this load is in flight).
        let generation = runtime.current_generation_unlocked();
        let (source, html) = match omtn_shell::read_active_entry(&app_data_dir, &entry) {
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
        // gitea#19 follow-up (page-level binding, codex round-3 review): the
        // health check may only be committed by the WebView the page was served
        // to, so the source this ONE read produced is recorded against the
        // generation captured before it AND this window's label (plus the
        // evidence hook below, which logs where the page went and whether its
        // build stamp disagrees with the updater's live version).
        (html, Some((runtime, app_data_dir, load, generation, source)))
    };
    // Issue #18 §6.3: an OTA-bundled OLDER omta cannot know about profiles
    // and would read/write the unprefixed web keys. A non-default profile
    // only serves pages that advertise the capability; the default profile
    // keeps working with old bundles (upgrade compatibility).
    let served_profile = window_profile(&window);
    // A window whose binding names a profile that is no longer ACTIVE (for
    // example a delete that started after this window was built) must not
    // fall through to default's URL/CSP or an untagged old bundle.
    if served_profile.is_none()
        && !unbound_window_may_use_legacy_default(window.app_handle())
    {
        return Err(format!(
            "window {} is not bound to an active profile",
            window.label()
        ));
    }
    if entry == "terminal.html" && (!declares_omta_capability(&html, "workspace-first-v1")
        || !declares_omta_capability(&html, "remote-debug-direct-v1")) {
        html = fallback.to_string();
        if let Some((_, _, _, _, source)) = &mut served {
            *source = omtn_shell::ServedEntrySource::BundledFallback;
        }
    }
    let direct_device = served_profile.as_ref().and_then(|profile| profile.direct_device.as_ref());
    if matches!(entry.as_str(), "terminal.html" | "onboarding.html")
        && direct_device.is_some()
        && !declares_omta_capability(&html, "direct-profile-v1")
    {
        html = fallback.to_string();
        if let Some((_, _, _, _, source)) = &mut served {
            *source = omtn_shell::ServedEntrySource::BundledFallback;
        }
    }
    if served_profile.as_ref().is_some_and(|p| {
        p.id != DEFAULT_PROFILE_ID
            && matches!(
                entry.as_str(),
                "terminal.html" | "admin.html" | "index.html" | "trusted-devices.html"
            )
            && !declares_omta_capability(&html, "multi-profile-v1")
    }) {
        return Err(
            "the active omta bundle does not support multi-profile (multi-profile-v1);              update omta before using this profile"
                .to_string(),
        );
    }
    if let Some((runtime, app_data_dir, load, generation, source)) = served {
        runtime.record_served_entry(load, generation, &reporter, &entry, source);
        omtn_shell::audit_served_entry(&entry, source.as_str(), &html, &app_data_dir);
    }
    // Issue #2: narrow the served page's CSP connect-src to the configured
    // API root so an in-page XSS cannot exfiltrate over fetch/XHR/WS to
    // arbitrary origins. onboarding.html is exempt — its job is to probe
    // the server the user is ABOUT to configure. See
    // omtn_shell::pin_entry_csp_connect_src for semantics and fail-open
    // behavior.
    let html = if omtn_shell::entry_needs_csp_pin(&entry) {
        // Pin to THIS window's profile, not to whatever profile booted first:
        // two windows on two omts must each receive their own connect-src.
        let profile_id =
            window_profile_id(&window).unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string());
        let pinned = direct_device.map(|device| format!("http://{}", device.address))
            .or_else(|| served_profile.map(|profile| profile.web_base_url))
            .or_else(|| configured_api_base_url_for(&profile_id));
        omtn_shell::pin_entry_csp_connect_src(&html, pinned.as_deref())
    } else {
        html
    };
    Ok(html)
}

/// Issue #2: the single resolution both `onboarding_get_server_url` and the
/// CSP connect-src pin use — the page and the pin must resolve the SAME
/// origin, or a pinned document would block the server the page calls
/// (codex review: the pin previously used only the normalized form while
/// the page fell back to the raw saved value).
fn configured_api_base_url_for(profile_id: &str) -> Option<String> {
    let cfg = read_config_for_profile(profile_id);
    let raw_saved = cfg["web_base_url"]
        .as_str()
        .or_else(|| cfg["server_url"].as_str())
        .map(str::to_string);
    resolve_saved_web_base_url_for(profile_id)
        .ok()
        .flatten()
        .or(raw_saved)
}

/// True when `omta_manifest_url` is present and non-blank in the stored
/// config — i.e. the channel was explicitly re-rooted by the user. Anything
/// else (missing key, blank string) means the effective channel is the
/// zero-config default ([`DEFAULT_OMTA_MANIFEST_URL`]).
fn omta_manifest_url_explicitly_configured(cfg: &serde_json::Value) -> bool {
    cfg["omta_manifest_url"]
        .as_str()
        .is_some_and(|value| !value.trim().is_empty())
}

/// Zero-config default channel: the official GitHub release channel, verified
/// against the build's embedded release key via validate_update_config's
/// builtin-pin fallback. An explicitly stored URL always wins — a self-hosted
/// or mirrored channel (the old `<server>/dist/omta-update.json` shape, or a
/// gitea release-host channel) is just an explicit URL pointing at its
/// manifest, so no dedicated config shape is needed.
fn default_omta_manifest_url() -> String {
    DEFAULT_OMTA_MANIFEST_URL.to_string()
}

fn read_omta_update_config_from_value(cfg: &serde_json::Value) -> omtn_shell::OmtaUpdateConfig {
    let explicit_manifest_url = cfg["omta_manifest_url"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    omtn_shell::OmtaUpdateConfig {
        update_enabled: cfg["omta_update_enabled"].as_bool().unwrap_or(false),
        manifest_url: Some(explicit_manifest_url.unwrap_or_else(default_omta_manifest_url)),
        allow_http: cfg["omta_allow_http"].as_bool().unwrap_or(false),
        pinned_pubkey_b64: cfg["omta_pinned_pubkey_b64"].as_str().map(str::to_string),
    }
}

/// A submit that just echoes the current default URL — exactly what a form
/// loaded from `omta_update_get_config` produces when the user only flips
/// another toggle — must not re-root the default into storage: normalize it
/// back to "follow" (None). Any other value is a real channel decision and
/// flows through the confirm gate unchanged.
fn normalize_submitted_manifest_url(
    mut config: omtn_shell::OmtaUpdateConfig,
    stored: &serde_json::Value,
) -> omtn_shell::OmtaUpdateConfig {
    if omta_manifest_url_explicitly_configured(stored) {
        return config;
    }
    if config.manifest_url.as_deref().map(str::trim) == Some(default_omta_manifest_url().as_str()) {
        config.manifest_url = None;
    }
    config
}

/// Validate a submission against its EFFECTIVE channel: an empty manifest
/// URL means "follow the default", so the view used for the confirm gate —
/// comparison AND display — carries the default URL instead of a null. The
/// VIEW PERSISTED TO DISK must come from validating the raw submission
/// instead; storing this view would freeze the default URL.
fn validated_effective_submission(
    mut config: omtn_shell::OmtaUpdateConfig,
    // Deliberately unused: the view persisted to disk must come from the raw
    // submission — the caller's confirm gate is what compares against the
    // stored channel. Renamed for the -D warnings gate; no behavior change.
    _stored: &serde_json::Value,
    previous_pin: Option<&str>,
) -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    // A blank URL is "follow", not a literal empty-string URL — validate
    // would trim it to None afterwards anyway, so project it FIRST or a
    // blank submit would gate as "URL → none" while actually following.
    if config
        .manifest_url
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        config.manifest_url = None;
    }
    if config.manifest_url.is_none() {
        config.manifest_url = Some(default_omta_manifest_url());
    }
    omtn_shell::validate_update_config(config, previous_pin, BUILTIN_OMTA_PUBKEY_B64)
}

/// Serializes every update-channel write. The gate decision must be made
/// against the same stored state the write lands on — the probe-then-apply
/// gap in `omta_update_set_config` let a racing command silently roll back a
/// channel change the user had just confirmed through the dialog (#189 N2
/// review). The guard is only ever held across synchronous disk I/O, never
/// across an await.
pub(crate) fn omta_config_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_omta_update_config_to_value(
    cfg: &mut serde_json::Value,
    update: &omtn_shell::OmtaUpdateConfigView,
) {
    cfg["omta_update_enabled"] = serde_json::Value::Bool(update.update_enabled);
    cfg["omta_allow_http"] = serde_json::Value::Bool(update.allow_http);
    cfg["omta_manifest_url"] = update
        .manifest_url
        .as_ref()
        .map_or(serde_json::Value::Null, |value| {
            serde_json::Value::String(value.clone())
        });
    cfg["omta_pinned_pubkey_b64"] = update
        .pinned_pubkey_b64
        .as_ref()
        .map_or(serde_json::Value::Null, |value| {
            serde_json::Value::String(value.clone())
        });
}

fn current_omta_update_config() -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    let stored = read_config();
    let mut view = omtn_shell::validate_update_config(
        read_omta_update_config_from_value(&stored),
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    view.manifest_url_derived = !omta_manifest_url_explicitly_configured(&stored);
    Ok(view)
}

/// issue #16 W5-05: origins the page may have a release catalog fetched
/// from natively (see `installer::assert_page_catalog_url`) — the official
/// channels plus the sources the user CONFIRMED natively: the saved omta
/// manifest and the saved omtn catalog, both written only through gated
/// commands.
///
/// The server root is deliberately NOT a source (codex round 3). Saving an
/// API root and authorizing a host to provide install catalogs are two
/// different decisions: the first root is written WITHOUT a confirmation
/// (`server-url-change` is not a first-set kind, so the page alone decides
/// it on first run — onboarding input or the page's legacy localStorage
/// value), and the catalog signature is only checked after the request went
/// out. A self-hosted mirror keeps working because "apply default mirror"
/// saves its omta manifest (and omtn catalog) through the confirm gates
/// first, which puts that origin on this list.
pub(crate) fn trusted_release_origins() -> Vec<String> {
    trusted_release_origins_at(&read_config())
}

/// Same computation on an already-read store, so the rule is testable
/// without touching the process environment.
fn trusted_release_origins_at(stored: &serde_json::Value) -> Vec<String> {
    let mut saved: Vec<String> = Vec::new();
    // The omta channel as `current_omta_update_config` would resolve it,
    // minus the file read.
    if let Ok(cfg) = omtn_shell::validate_update_config(
        read_omta_update_config_from_value(stored),
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    ) {
        saved.extend(cfg.manifest_url);
    }
    saved.push(
        shell_config::omtn_update_catalog_url_from_value(stored).to_string(),
    );
    installer::trusted_release_origins_from(saved)
}

/// Fail-closed config read for activation paths (codex round-3 P1-2):
/// unlike `read_config_at`, which defaults to an empty object so UI paths
/// keep working, this distinguishes "no config file" (normal first run →
/// empty view, builtin-pin fallback applies) from an unreadable/corrupt
/// file (Err → the caller refuses to activate rather than verifying
/// against a guessed key).
fn try_read_config_value_at(store: Option<&std::path::Path>) -> Result<serde_json::Value, String> {
    let Some(path) = store else {
        return Ok(serde_json::Value::Object(Default::default()));
    };
    match std::fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|error| format!("stored config corrupt: {error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(serde_json::Value::Object(Default::default()))
        }
        Err(error) => Err(format!("stored config unreadable: {error}")),
    }
}

/// The hot-swap activation pin from the CURRENT stored config (explicit
/// pin → builtin fallback, same shape as the android command's
/// `read_effective_activation_pin`). None when the config is unreadable,
/// corrupt, or fails validation — activation then refuses and quarantines
/// instead of verifying against a guessed key. Path-parameterized so the
/// fail-closed behavior is host-testable.
fn activation_pin_at(store: Option<&std::path::Path>) -> Option<String> {
    let stored = match try_read_config_value_at(store) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("omta activation pin unavailable: {error}; refusing to activate");
            return None;
        }
    };
    omtn_shell::validate_update_config(
        read_omta_update_config_from_value(&stored),
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    )
    .ok()?
    .pinned_pubkey_b64
}

#[tauri::command]
fn omta_update_get_config() -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    current_omta_update_config()
}

#[tauri::command]
async fn omta_update_set_config(
    app: tauri::AppHandle,
    config: omtn_shell::OmtaUpdateConfig,
) -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    let current = current_omta_update_config()?;
    let stored = read_config();
    // Echoing the derived URL is a no-op, not a channel decision (see
    // normalize_submitted_manifest_url); the gate then compares and displays
    // the EFFECTIVE channel (an empty submit projects onto the derived
    // default), while the persisted view keeps the raw submission so an
    // empty URL stays "follow".
    let config = normalize_submitted_manifest_url(config, &stored);
    let config_value = serde_json::to_value(&config).map_err(|e| e.to_string())?;
    let validated =
        validated_effective_submission(config, &stored, current.pinned_pubkey_b64.as_deref())?;
    // Issue #128: rotating an already-pinned OTA pubkey re-roots the update
    // channel — require native confirmation. Issue #182: a FIRST-time pin
    // (None -> Some) re-roots it just as hard — a page that slipped into a
    // webview used to install its own signing key with no confirmation at
    // all — so any pin change, first set included, goes through the gate.
    // Issue #189 (N2): the gate covers the whole channel, not just the pin —
    // a changed manifest_url re-roots the update source and enabling
    // allow_http downgrades to plaintext; both were silently reachable from
    // renderer JS while the pin stayed put. Disabling allow_http strictens
    // and applies directly. `prepare_forced` because the caller's judgement
    // is richer than prepare's pin-only "unchanged → skip" shortcut.
    let pin_rotation = validated.pinned_pubkey_b64 != current.pinned_pubkey_b64;
    if omtn_shell::update_channel_confirm_required(&current, &validated) {
        let mut fields = vec![
            omtn_confirm::ConfirmField {
                label: "nc_channel_url_current".to_string(),
                value: current
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "nc_value_none".to_string()),
                value_is_key: current.manifest_url.is_none(),
            },
            omtn_confirm::ConfirmField {
                label: "nc_channel_url_manifest".to_string(),
                value: validated
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "nc_value_none".to_string()),
                value_is_key: validated.manifest_url.is_none(),
            },
        ];
        if pin_rotation {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_channel_key_current".to_string(),
                value: current.pinned_pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_channel_key_new".to_string(),
                value: validated.pinned_pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
        }
        if validated.allow_http && !current.allow_http {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_channel_http".to_string(),
                value: "nc_channel_http_enabled".to_string(),
                value_is_key: true,
            });
        }
        let token = confirm_store().prepare_forced(
            omtn_confirm::ConfirmRequest {
                kind: "omta-update-channel-change".to_string(),
                title: "nc_channel_change_title".to_string(),
                message: "nc_channel_change_message".to_string(),
                fields,
            },
            config_value,
        )?;
        let rx = confirm_store().attach_waiter(&token)?;
        set_active_confirm_token(Some(token.clone()));
        open_sensitive_confirm_window(&app, &token)?;
        wait_for_confirm_decision(&app, rx, "update channel change declined or not applied")
            .await?;
        return current_omta_update_config();
    }
    // Direct apply — re-validate against the state that is on disk NOW, under
    // the write lock, and re-run the gate on it: the snapshot from the gate
    // check above may be stale (e.g. a confirmation just landed). Writing a
    // config that now constitutes a channel change would silently re-route
    // what the user just confirmed — refuse and make the caller retry.
    let _guard = omta_config_write_lock();
    let now = current_omta_update_config()?;
    let stored_now = read_config();
    let replay: omtn_shell::OmtaUpdateConfig =
        serde_json::from_value(config_value).map_err(|e| e.to_string())?;
    let replay = normalize_submitted_manifest_url(replay, &stored_now);
    let revalidated = validated_effective_submission(
        replay.clone(),
        &stored_now,
        now.pinned_pubkey_b64.as_deref(),
    )?;
    if omtn_shell::update_channel_confirm_required(&now, &revalidated) {
        return Err(
            "update channel changed since the gate check — save declined, retry".to_string(),
        );
    }
    // Persist the RAW submission shape (empty URL stays "follow"), re-validated.
    let stored_view = omtn_shell::validate_update_config(
        replay,
        now.pinned_pubkey_b64.as_deref(),
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    let mut stored = read_config();
    write_omta_update_config_to_value(&mut stored, &stored_view);
    write_config(&stored)?;
    // Report the freshly persisted, effective channel back to the renderer.
    current_omta_update_config()
}

/// Unified mirror channel switch (omta + omtn atomically).
///
/// Both omta and omtn artifacts are strictly verified against the pinned
/// Ed25519 signing key before install. Switching between HTTPS mirrors while
/// keeping the EXACT same pinned pubkey and `allow_http == false` preserves
/// the cryptographic trust root and applies atomically without popping up
/// duplicate approve windows. Rotating a pubkey or enabling plaintext HTTP
/// still requires ONE consolidated native confirmation covering both channels.
#[cfg(not(feature = "app-store"))]
#[tauri::command]
async fn mirror_update_channel_set(
    app: tauri::AppHandle,
    omta_config: omtn_shell::OmtaUpdateConfig,
    omtn_catalog_url: Option<String>,
    omtn_pubkey_b64: Option<String>,
) -> Result<serde_json::Value, String> {
    let current_omta = current_omta_update_config()?;
    let stored = read_config();
    let normalized_omta = normalize_submitted_manifest_url(omta_config, &stored);
    let validated_omta = validated_effective_submission(
        normalized_omta.clone(),
        &stored,
        current_omta.pinned_pubkey_b64.as_deref(),
    )?;
    let current_omtn = omtn_channel_state_from_value(&stored);
    let candidate_omtn = if omtn_catalog_url.is_some() || omtn_pubkey_b64.is_some() {
        Some(resolve_omtn_channel_candidate(
            &stored,
            omtn_catalog_url.as_deref(),
            omtn_pubkey_b64.as_deref(),
        )?)
    } else {
        None
    };

    let omta_pin_changed = validated_omta.pinned_pubkey_b64 != current_omta.pinned_pubkey_b64;
    let omta_http_downgrade = validated_omta.allow_http && !current_omta.allow_http;
    let omtn_pin_changed = candidate_omtn
        .as_ref()
        .is_some_and(|c| c.pubkey_b64.as_deref() != current_omtn.pubkey_b64.as_deref());
    // Reuse the exact channel trust gates from omta_update_set_config and
    // omtn_update_check_set: official HTTPS mirrors with identical pinned keys
    // switch silently; any non-official origin, pubkey rotation, or HTTP
    // downgrade goes through ONE consolidated native confirmation covering both.
    let omta_needs_confirm =
        omtn_shell::update_channel_confirm_required(&current_omta, &validated_omta);
    let omtn_needs_confirm = candidate_omtn
        .as_ref()
        .is_some_and(|c| omtn_channel_change_requires_confirm(&current_omtn, c));
    let needs_confirm = omta_needs_confirm || omtn_needs_confirm;

    let payload = serde_json::json!({
        "omta_config": normalized_omta,
        "expected_omta": {
            "manifest_url": current_omta.manifest_url,
            "allow_http": current_omta.allow_http,
            "pinned_pubkey_b64": current_omta.pinned_pubkey_b64,
        },
        "omtn": candidate_omtn.as_ref().map(|c| serde_json::json!({
            "expected": {
                "catalog_url": current_omtn.catalog_url,
                "pubkey_b64": current_omtn.pubkey_b64,
            },
            "candidate": {
                "catalog_url": c.stored_catalog_url,
                "pubkey_b64": c.pubkey_b64,
            },
        })),
    });

    if needs_confirm {
        let mut fields = vec![
            omtn_confirm::ConfirmField {
                label: "nc_channel_url_current".to_string(),
                value: current_omta
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "nc_value_none".to_string()),
                value_is_key: current_omta.manifest_url.is_none(),
            },
            omtn_confirm::ConfirmField {
                label: "nc_channel_url_manifest".to_string(),
                value: validated_omta
                    .manifest_url
                    .clone()
                    .unwrap_or_else(|| "nc_value_none".to_string()),
                value_is_key: validated_omta.manifest_url.is_none(),
            },
        ];
        if let Some(c) = &candidate_omtn {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_omtn_url_current".to_string(),
                value: current_omtn.catalog_url.clone(),
                value_is_key: false,
            });
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_omtn_url_new".to_string(),
                value: c.catalog_url.clone(),
                value_is_key: false,
            });
        }
        if omta_pin_changed {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_channel_key_current".to_string(),
                value: current_omta.pinned_pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_channel_key_new".to_string(),
                value: validated_omta.pinned_pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
        }
        if omtn_pin_changed {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_omtn_key_current".to_string(),
                value: current_omtn.pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_omtn_key_new".to_string(),
                value: candidate_omtn
                    .as_ref()
                    .and_then(|c| c.pubkey_b64.clone())
                    .unwrap_or_default(),
                value_is_key: false,
            });
        }
        if omta_http_downgrade {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_channel_http".to_string(),
                value: "nc_channel_http_enabled".to_string(),
                value_is_key: true,
            });
        }
        let token = confirm_store().prepare_forced(
            omtn_confirm::ConfirmRequest {
                kind: "mirror-update-channel-change".to_string(),
                title: "nc_channel_change_title".to_string(),
                message: "nc_channel_change_message".to_string(),
                fields,
            },
            payload,
        )?;
        let rx = confirm_store().attach_waiter(&token)?;
        set_active_confirm_token(Some(token.clone()));
        open_sensitive_confirm_window(&app, &token)?;
        wait_for_confirm_decision(&app, rx, "update channel change declined or not applied")
            .await?;
    } else {
        // Direct apply (official mirrors only): re-verify baseline AND re-gate
        // under the shared write lock so a concurrent custom-channel change
        // cannot be silently bypassed.
        apply_confirmed_mirror_channel_inner(&payload, true)?;
    }
    Ok(serde_json::json!({
        "omta": current_omta_update_config()?,
        "omtn": omtn_update_check_settings()?,
    }))
}

#[cfg(not(feature = "app-store"))]
fn apply_confirmed_mirror_channel(payload: &serde_json::Value) -> Result<(), String> {
    apply_confirmed_mirror_channel_inner(payload, false)
}

#[cfg(not(feature = "app-store"))]
fn apply_confirmed_mirror_channel_inner(
    payload: &serde_json::Value,
    require_no_confirm: bool,
) -> Result<(), String> {
    let _guard = omta_config_write_lock();
    let mut cfg = read_config();
    apply_confirmed_mirror_channel_to_value(&mut cfg, payload, require_no_confirm)?;
    write_config(&cfg)
}

#[cfg(not(feature = "app-store"))]
fn apply_confirmed_mirror_channel_to_value(
    cfg: &mut serde_json::Value,
    payload: &serde_json::Value,
    require_no_confirm: bool,
) -> Result<(), String> {
    let now_omta = omtn_shell::validate_update_config(
        read_omta_update_config_from_value(cfg),
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    if let Some(exp) = payload.get("expected_omta").filter(|v| v.is_object()) {
        let exp_url = exp.get("manifest_url").and_then(|v| v.as_str()).map(str::to_string);
        let exp_http = exp.get("allow_http").and_then(|v| v.as_bool()).unwrap_or(false);
        let exp_pin = exp
            .get("pinned_pubkey_b64")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if exp_url != now_omta.manifest_url
            || exp_http != now_omta.allow_http
            || exp_pin != now_omta.pinned_pubkey_b64
        {
            return Err(
                "omta update channel changed since confirmation — save declined, retry".to_string(),
            );
        }
    }
    let replay_omta: omtn_shell::OmtaUpdateConfig =
        serde_json::from_value(payload["omta_config"].clone()).map_err(|e| e.to_string())?;
    let replay_omta = normalize_submitted_manifest_url(replay_omta, cfg);
    if require_no_confirm {
        let revalidated = validated_effective_submission(
            replay_omta.clone(),
            cfg,
            now_omta.pinned_pubkey_b64.as_deref(),
        )?;
        if omtn_shell::update_channel_confirm_required(&now_omta, &revalidated) {
            return Err(
                "update channel changed since the gate check — save declined, retry".to_string(),
            );
        }
    }
    let stored_omta = omtn_shell::validate_update_config(
        replay_omta,
        now_omta.pinned_pubkey_b64.as_deref(),
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    if let Some(omtn_part) = payload.get("omtn").filter(|v| v.is_object()) {
        if require_no_confirm {
            let now_omtn = omtn_channel_state_from_value(cfg);
            let cand_omtn = resolve_omtn_channel_candidate(
                cfg,
                omtn_part["candidate"]["catalog_url"].as_str(),
                omtn_part["candidate"]["pubkey_b64"].as_str(),
            )?;
            if omtn_channel_change_requires_confirm(&now_omtn, &cand_omtn) {
                return Err(
                    "omtn update channel changed since the gate check — save declined, retry"
                        .to_string(),
                );
            }
        }
        apply_confirmed_omtn_update_source_to_value(cfg, omtn_part)?;
    }
    write_omta_update_config_to_value(cfg, &stored_omta);
    Ok(())
}

#[tauri::command]
async fn omta_update_get_status(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<OmtaUpdateStatus, String> {
    if cfg!(feature = "app-store") {
        return Ok(OmtaUpdateStatus {
            state: "up_to_date".to_string(),
            current_version: shell_config::bundled_web_assets_version().to_string(),
            latest_version: None,
            built_at: None,
            message: String::new(),
            source: Some("bundled".to_string()),
        });
    }
    let runtime = app.state::<omtn_shell::OmtaRuntime>().inner().clone();
    let reporter = window.label().to_string();
    let app_data_dir = app.path().app_data_dir().ok();
    tauri::async_runtime::spawn_blocking(move || {
        let state = runtime.snapshot()?;
        let mut status = omtn_shell::omta_update_status_from_state(&state);
        let source = match runtime.served_source_for(&reporter) {
            Some(omtn_shell::ServedEntrySource::Active) => "ota",
            Some(omtn_shell::ServedEntrySource::BundledFallback) => "bundled",
            None => {
                let active_exists = app_data_dir
                    .as_deref()
                    .is_some_and(|dir| dir.join("web/active/terminal.html").is_file());
                if active_exists { "ota" } else { "bundled" }
            }
        };
        status.source = Some(source.to_string());
        Ok(status)
    })
    .await
    .map_err(|error| error.to_string())?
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
    let config = current_omta_update_config()?;
    let runtime = runtime.inner().clone();
    let check_runtime = runtime.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        match target {
            Some(version) => check_runtime.check_for_version(
                &config, crate::proxy_config::egress_for_updater(), Some(&version),
            ),
            None => check_runtime.check_for_update(&config, crate::proxy_config::egress_for_updater()),
        }
    })
    .await
    .map_err(|error| error.to_string())??;
    let current_version = runtime.snapshot()?.current_version;
    Ok(match outcome {
        omta_updater::InstallOutcome::UpToDate => OmtaUpdateStatus {
            state: "up_to_date".to_string(),
            current_version,
            latest_version: None,
            built_at: None,
            message: "omta is up to date".to_string(),
            source: None,
        },
        omta_updater::InstallOutcome::Quarantined { version } => OmtaUpdateStatus {
            state: "quarantined".to_string(),
            current_version,
            latest_version: Some(version.clone()),
            built_at: None,
            message: format!("omta {version} is quarantined after a failed health check"),
            source: None,
        },
        omta_updater::InstallOutcome::UpdateReady {
            new_version,
            built_at,
            ..
        } => OmtaUpdateStatus {
            state: "update_ready".to_string(),
            current_version,
            latest_version: Some(new_version.clone()),
            built_at: Some(built_at),
            message: format!("omta {new_version} will activate after restart"),
            source: None,
        },
    })
}

/// Side-effect-free probe: fetch and verify the signed manifest, compare
/// versions, and report availability without downloading or staging. omta uses
/// this to show a new version and ask for confirmation before applying it.
#[tauri::command]
async fn omta_update_probe(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
) -> Result<OmtaUpdateStatus, String> {
    let config = current_omta_update_config()?;
    let runtime = runtime.inner().clone();
    let probe_runtime = runtime.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        probe_runtime.probe_for_update(&config, crate::proxy_config::egress_for_updater())
    })
    .await
    .map_err(|error| error.to_string())??;
    let current_version = runtime.snapshot()?.current_version;
    Ok(match outcome {
        omta_updater::ProbeOutcome::UpToDate => OmtaUpdateStatus {
            state: "up_to_date".to_string(),
            current_version,
            latest_version: None,
            built_at: None,
            message: "omta is up to date".to_string(),
            source: None,
        },
        omta_updater::ProbeOutcome::UpdateReady {
            new_version,
            built_at,
        } => OmtaUpdateStatus {
            state: "update_ready".to_string(),
            current_version,
            latest_version: Some(new_version.clone()),
            built_at: Some(built_at),
            message: format!("omta {new_version} is staged and awaiting activation"),
            source: None,
        },
        omta_updater::ProbeOutcome::Quarantined { version } => OmtaUpdateStatus {
            state: "quarantined".to_string(),
            current_version,
            latest_version: Some(version.clone()),
            built_at: None,
            message: format!("omta {version} is quarantined after a failed health check"),
            source: None,
        },
        omta_updater::ProbeOutcome::Available {
            new_version,
            built_at,
        } => OmtaUpdateStatus {
            state: "available".to_string(),
            current_version,
            latest_version: Some(new_version.clone()),
            built_at: Some(built_at),
            message: format!("omta {new_version} is available"),
            source: None,
        },
    })
}

fn valid_omta_version(version: &str) -> bool {
    omtn_shell::valid_omta_version(version)
}

// ---- omtn self-update check (gitea#27) --------------------------------------
//
// The Sources & Updates page's omtn block stores its startup-check flag on
// the shell (desktop.json) and runs "check now" through these commands. The
// check is NOTIFY-ONLY: desktop policy forbids self-update downloads, so the
// status carries a download-page link for omta to render and nothing else.

/// Human-facing releases page for the "update available" link (omtn-desktop
/// artifacts live in the release-omtn component repo). Only surfaced when
/// the check runs on the OFFICIAL channel — a custom catalog URL has no
/// known download page, and pointing the user at the raw metainfo.json
/// would be nonsense (codex review P2#11).
const OMTN_UPDATE_DOWNLOAD_PAGE: &str =
    "https://github.com/oh-my-term/release-omtn/releases/latest";

#[derive(Clone, serde::Serialize)]
struct OmtnUpdateCheckStatus {
    /// "up_to_date" | "update_available"
    state: String,
    current_version: String,
    latest_version: String,
    /// Empty when the channel is custom — the page shows "get it from your
    /// update source" instead of a link.
    download_url: String,
    /// The latest train's artifact for THIS build's platform, from the same
    /// verified catalog fetch — the version popup renders its download card
    /// from this and never re-fetches the catalog page-side (one network
    /// path, one proxy story; 2026-09-20 dual-implementation fix).
    /// None when the catalog lists no desktop artifact for this platform.
    #[serde(skip_serializing_if = "Option::is_none")]
    platform_artifact: Option<OmtnUpdateArtifact>,
    /// The verified catalog URL that produced `platform_artifact` so the
    /// installer download pipeline verifies the exact same catalog (including
    /// custom mirrors and versioned `metainfo-v<ver>.json` catalogs).
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog_url: Option<String>,
}

/// One downloadable installer entry, derived from the verified metainfo.
#[derive(Clone, serde::Serialize)]
struct OmtnUpdateArtifact {
    /// Asset key, e.g. `omtn-desktop-macos-arm64-v4.2.6.app.tar.gz`.
    key: String,
    /// Structured platform key (`macos/arm64`, …) for the page's lookup.
    platform: String,
    /// The train version the artifact belongs to.
    version: String,
    size: u64,
    sha256: String,
    /// Download URL derived from the catalog's channel layout — GitHub
    /// flat, Gitee mirror flat, or the self-hosted dist directory.
    url: String,
    generated_at: Option<String>,
}

/// The catalog platform key for the desktop build being checked.
fn current_desktop_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macos/arm64",
        ("macos", _) => "macos/amd64",
        ("windows", "x86_64") => "windows/amd64",
        ("linux", "x86_64") => "linux/amd64",
        ("linux", "aarch64") => "linux/arm64",
        _ => "",
    }
}

/// Pick the latest train's desktop artifact for this platform out of the
/// verified metainfo and derive its download URL. Extra keys the catalog
/// may list for a platform (`_unsigned`, mirrors) are ignored — the plain
/// `omtn-desktop-<platform>-v<version>` asset is the installer.
fn current_platform_artifact(
    metainfo: &omt_common::metainfo::Metainfo,
    catalog_url: &str,
) -> Option<OmtnUpdateArtifact> {
    let platform = current_desktop_platform();
    if platform.is_empty() {
        return None;
    }
    let expected_suffix = format!("-v{}", metainfo.project_version);
    let (key, entry) = metainfo
        .binaries
        .iter()
        .find(|(key, entry)| {
            entry.platform == platform
                && key.starts_with("omtn-desktop-")
                && key.contains(&expected_suffix)
        })
        .or_else(|| {
            metainfo
                .binaries
                .iter()
                .find(|(key, entry)| entry.platform == platform && key.starts_with("omtn-desktop-"))
        })?;
    let version = metainfo.project_version.clone();
    let url = installer::derive_artifact_url_for_page(catalog_url, key).ok()?;
    Some(OmtnUpdateArtifact {
        key: key.clone(),
        platform: platform.to_string(),
        version,
        size: entry.size,
        sha256: entry.sha256.clone(),
        url,
        generated_at: entry.generated_at.clone(),
    })
}

/// Decode a base64 pin into its 32 Ed25519 bytes.
fn decode_pin_b64(encoded: &str) -> Result<[u8; 32], String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| "pinned public key is not valid base64".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "pinned public key must be 32 bytes".to_string())
}

/// The sha256-hex fingerprint of a pin — the same display shape the omta
/// channel's settings view shows (omtn_shell::validate_pubkey).
fn omtn_pin_fingerprint(pin: &[u8; 32]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(pin);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Resolve the pin the omtn self-update check verifies against — the omtn
/// channel's OWN trust root: an explicitly stored `omtn_update_pubkey_b64`,
/// else the build's builtin release key. Deliberately independent of the
/// omta channel's pin (`current_omta_update_config`): the components verify
/// the same key FAMILY but a mirror operator may pin them separately, and
/// coupling them would let an omta-channel change silently re-root the
/// omtn check (codex review Q2 — no inheritance).
fn effective_omtn_release_pin(cfg: &serde_json::Value) -> Result<[u8; 32], String> {
    match shell_config::omtn_update_pubkey_from_value(cfg) {
        Some(encoded) => decode_pin_b64(encoded),
        None => BUILTIN_OMTA_PUBKEY_B64
            .ok_or_else(|| "no builtin release key compiled in".to_string())
            .and_then(decode_pin_b64),
    }
}

/// Dotted-numeric train version parse ("3.86.33"). Any empty or non-numeric
/// segment rejects the WHOLE version (None) — the comparison then fails
/// closed. Review follow-up: the earlier per-segment `unwrap_or(0)` turned a
/// malformed "4.x.0" into [4,0,0], which reported a phantom update over a
/// real 3.86 build.
fn parse_train_version(value: &str) -> Option<Vec<u64>> {
    value
        .trim()
        .split('.')
        .map(|segment| {
            if segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            segment.parse::<u64>().ok()
        })
        .collect()
}

/// Compare release versions: SemVer (including pre-releases like
/// `5.11.1-beta.2 < 5.11.1`) first via `omt_common::metainfo::release_version`,
/// falling back to dotted-numeric parsing for 4-segment versions (`3.86.33.1`).
/// Malformed versions on either side fail closed (return `false`).
fn is_newer_train_version(latest: &str, current: &str) -> bool {
    if let (Some(l), Some(c)) = (
        omt_common::metainfo::release_version(latest.trim()),
        omt_common::metainfo::release_version(current.trim()),
    ) {
        return l > c;
    }
    let (latest_parts, current_parts) =
        match (parse_train_version(latest), parse_train_version(current)) {
            (Some(latest_parts), Some(current_parts)) => (latest_parts, current_parts),
            _ => return false,
        };
    let len = latest_parts.len().max(current_parts.len());
    for index in 0..len {
        let latest_segment = latest_parts.get(index).copied().unwrap_or(0);
        let current_segment = current_parts.get(index).copied().unwrap_or(0);
        if latest_segment != current_segment {
            return latest_segment > current_segment;
        }
    }
    false
}

#[tauri::command]
fn omtn_update_check_settings() -> Result<serde_json::Value, String> {
    let cfg = read_config();
    // The fingerprint is display-only: an unresolvable pin (dev build with
    // no builtin key) must not take the whole settings view down.
    let fingerprint = effective_omtn_release_pin(&cfg)
        .ok()
        .map(|pin| omtn_pin_fingerprint(&pin));
    Ok(serde_json::json!({
        "enabled": shell_config::read_omtn_startup_check_from_value(&cfg),
        // New fields (sources rewrite): an older omta only reads `enabled`;
        // a newer one feature-detects `catalog_url` to decide whether the
        // shell supports source editing at all.
        "catalog_url": shell_config::omtn_update_catalog_url_from_value(&cfg),
        "catalog_url_configured": shell_config::omtn_update_catalog_url_configured_from_value(&cfg),
        "pubkey_configured": shell_config::omtn_update_pubkey_from_value(&cfg).is_some(),
        "pubkey_fingerprint": fingerprint,
    }))
}

/// The channel state as one comparable snapshot: the EFFECTIVE catalog URL
/// (value-based — a stored copy of the official URL reads as the default,
/// codex review P2#06) and the effective pin key (None = builtin).
struct OmtnChannelState {
    catalog_url: String,
    pubkey_b64: Option<String>,
}

fn omtn_channel_state_from_value(cfg: &serde_json::Value) -> OmtnChannelState {
    OmtnChannelState {
        catalog_url: shell_config::omtn_update_catalog_url_from_value(cfg).to_string(),
        pubkey_b64: shell_config::omtn_update_pubkey_from_value(cfg).map(str::to_string),
    }
}

/// The normalized candidate a set/validate submission resolves to, on top
/// of the config that is on disk right now: absent fields inherit the
/// stored value (patch semantics), `Some("")` resets to the default
/// channel / builtin key. `stored_catalog_url` is the WRITE shape — None
/// for the official channel, so a stored explicit copy of the official URL
/// can never reappear as a phantom "custom" channel.
struct OmtnChannelCandidate {
    catalog_url: String,
    stored_catalog_url: Option<String>,
    pubkey_b64: Option<String>,
}

fn resolve_omtn_channel_candidate(
    cfg: &serde_json::Value,
    catalog_url: Option<&str>,
    pubkey_b64: Option<&str>,
) -> Result<OmtnChannelCandidate, String> {
    let catalog_url = match catalog_url {
        None => shell_config::omtn_update_catalog_url_from_value(cfg).to_string(),
        Some(raw) if raw.trim().is_empty() => {
            shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL.to_string()
        }
        Some(raw) => shell_config::normalize_omtn_update_catalog_url(raw)?,
    };
    let stored_catalog_url =
        (catalog_url != shell_config::DEFAULT_OMTN_UPDATE_CATALOG_URL).then(|| catalog_url.clone());
    let pubkey_b64 = match pubkey_b64 {
        None => shell_config::omtn_update_pubkey_from_value(cfg).map(str::to_string),
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => Some(shell_config::normalize_omtn_update_pubkey(raw)?.0),
    };
    Ok(OmtnChannelCandidate {
        catalog_url,
        stored_catalog_url,
        pubkey_b64,
    })
}

/// Whether moving from `current` to `candidate` changes the signing key.
/// Every metainfo catalog and binary is strictly Ed25519 signature-verified
/// against `pubkey_b64`, so switching HTTPS mirror URLs while keeping the
/// exact same signing key preserves the trust root and applies without an
/// extra confirmation popup.
fn omtn_channel_change_requires_confirm(
    current: &OmtnChannelState,
    candidate: &OmtnChannelCandidate,
) -> bool {
    current.pubkey_b64.as_deref() != candidate.pubkey_b64.as_deref()
}

#[tauri::command]
async fn omtn_update_check_set(
    app: tauri::AppHandle,
    enabled: Option<bool>,
    catalog_url: Option<String>,
    pubkey_b64: Option<String>,
) -> Result<serde_json::Value, String> {
    // One snapshot answers candidate AND gate decision — the confirmed
    // dialog fields and the stored payload must derive from the same read
    // (codex review round-2 #02: separate reads let the gate, the fields
    // and the payload disagree).
    let (current, candidate) = {
        let cfg = read_config();
        let current = omtn_channel_state_from_value(&cfg);
        let candidate =
            resolve_omtn_channel_candidate(&cfg, catalog_url.as_deref(), pubkey_b64.as_deref())?;
        (current, candidate)
    };
    if omtn_channel_change_requires_confirm(&current, &candidate) {
        let mut fields = vec![
            omtn_confirm::ConfirmField {
                label: "nc_omtn_url_current".to_string(),
                value: current.catalog_url.clone(),
                value_is_key: false,
            },
            omtn_confirm::ConfirmField {
                label: "nc_omtn_url_new".to_string(),
                value: candidate.catalog_url.clone(),
                value_is_key: false,
            },
        ];
        if candidate.pubkey_b64.as_deref() != current.pubkey_b64.as_deref() {
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_omtn_key_current".to_string(),
                value: current.pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
            fields.push(omtn_confirm::ConfirmField {
                label: "nc_omtn_key_new".to_string(),
                value: candidate.pubkey_b64.clone().unwrap_or_default(),
                value_is_key: false,
            });
        }
        // Pending payload binds the FULL candidate the dialog displays plus
        // the baseline it was computed against (codex review round-2 #02):
        // the resolver applies the candidate verbatim and REFUSES if the
        // live channel no longer matches the baseline — a concurrent change
        // can never combine with this approval into a state the user never
        // saw. The startup toggle rides along (patch semantics).
        let payload = serde_json::json!({
            "expected": {
                "catalog_url": current.catalog_url,
                "pubkey_b64": current.pubkey_b64,
            },
            "candidate": {
                "catalog_url": candidate.stored_catalog_url,
                "pubkey_b64": candidate.pubkey_b64,
            },
            "enabled": enabled,
        });
        let token = confirm_store().prepare_forced(
            omtn_confirm::ConfirmRequest {
                kind: "omtn-update-channel-change".to_string(),
                title: "nc_omtn_channel_change_title".to_string(),
                message: "nc_omtn_channel_change_message".to_string(),
                fields,
            },
            payload,
        )?;
        let rx = confirm_store().attach_waiter(&token)?;
        set_active_confirm_token(Some(token.clone()));
        open_sensitive_confirm_window(&app, &token)?;
        wait_for_confirm_decision(
            &app,
            rx,
            "omtn update channel change declined or not applied",
        )
        .await?;
        return omtn_update_check_settings();
    }
    // Direct apply — enabled-only or an identical channel value. The gate
    // decision above ran on an UNLOCKED snapshot; re-resolve and re-gate
    // under the shared write lock so a channel change that raced in between
    // cannot be silently clobbered by this no-confirm write (codex review
    // round-2 #01 — the same re-gate the omta channel's direct path runs).
    let _guard = omta_config_write_lock();
    let mut cfg = read_config();
    if catalog_url.is_some() || pubkey_b64.is_some() {
        let now = omtn_channel_state_from_value(&cfg);
        let candidate_now =
            resolve_omtn_channel_candidate(&cfg, catalog_url.as_deref(), pubkey_b64.as_deref())?;
        if omtn_channel_change_requires_confirm(&now, &candidate_now) {
            return Err(
                "omtn update channel changed since the gate check — save declined, retry"
                    .to_string(),
            );
        }
    }
    if let Some(enabled) = enabled {
        shell_config::write_omtn_startup_check_to_value(&mut cfg, enabled);
    }
    if catalog_url.is_some() || pubkey_b64.is_some() {
        shell_config::write_omtn_update_source_to_value(
            &mut cfg,
            catalog_url.as_deref(),
            pubkey_b64.as_deref(),
        );
    }
    write_config(&cfg)?;
    omtn_update_check_settings()
}

/// Confirm-gated commit for the omtn update channel (see the set command):
/// applies the FULL confirmed candidate under the shared write lock, but
/// only while the live channel still matches the baseline the user's
/// approval was computed against — otherwise refuse (the approval no
/// longer describes what this write would do).
fn apply_confirmed_omtn_update_source(payload: &serde_json::Value) -> Result<(), String> {
    let _guard = omta_config_write_lock();
    let mut cfg = read_config();
    apply_confirmed_omtn_update_source_to_value(&mut cfg, payload)?;
    write_config(&cfg)
}

/// The pure core of the confirmed commit, on a config VALUE — the unit
/// tests exercise this directly (the wrapper's read_config/write_config
/// touch the real desktop.json; a test calling the wrapper would both read
/// a machine-dependent baseline and pollute the host config, which is
/// exactly how the first version of the matrix test failed).
fn apply_confirmed_omtn_update_source_to_value(
    cfg: &mut serde_json::Value,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let now = omtn_channel_state_from_value(cfg);
    let expected_url = payload["expected"]["catalog_url"].as_str().unwrap_or("");
    let expected_key = payload["expected"]["pubkey_b64"].as_str();
    if expected_url != now.catalog_url || expected_key != now.pubkey_b64.as_deref() {
        return Err(
            "omtn update channel changed since confirmation — save declined, retry".to_string(),
        );
    }
    if let Some(enabled) = payload["enabled"].as_bool() {
        shell_config::write_omtn_startup_check_to_value(cfg, enabled);
    }
    shell_config::write_omtn_update_source_to_value(
        cfg,
        payload["candidate"]["catalog_url"].as_str(),
        payload["candidate"]["pubkey_b64"].as_str(),
    );
    Ok(())
}

/// Side-effect-free candidate validation for the settings "verify" button:
/// fetch + verify the catalog the WOULD-BE config points at and report what
/// it carries. Never writes config, never downloads artifacts. The page
/// must run this before offering to save a changed source/key; `set`
/// normalizes the same inputs, so the validated candidate and the saved
/// candidate are derived by the same code.
#[derive(Clone, serde::Serialize)]
struct OmtnChannelProbe {
    catalog_url: String,
    latest_version: String,
    pubkey_fingerprint: String,
}

#[tauri::command]
async fn omtn_update_channel_validate(
    _app: tauri::AppHandle,
    catalog_url: Option<String>,
    pubkey_b64: Option<String>,
) -> Result<OmtnChannelProbe, String> {
    let candidate = {
        let cfg = read_config();
        resolve_omtn_channel_candidate(&cfg, catalog_url.as_deref(), pubkey_b64.as_deref())?
    };
    let probe_cfg = serde_json::json!({
        "omtn_update_catalog_url": candidate.catalog_url,
        "omtn_update_pubkey_b64": candidate.pubkey_b64,
    });
    let pin = effective_omtn_release_pin(&probe_cfg)?;
    let fingerprint = omtn_pin_fingerprint(&pin);
    let catalog_url = candidate.catalog_url.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let metainfo = installer::fetch_and_verify_metainfo(
            &catalog_url,
            &pin,
            &crate::proxy_config::egress_for_updater(), // #3 §4
        )?;
        Ok(OmtnChannelProbe {
            catalog_url,
            latest_version: metainfo.project_version,
            pubkey_fingerprint: fingerprint,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Side-effect-free candidate validation for the omta channel's settings
/// "verify" button — the omta counterpart of omtn_update_channel_validate.
/// Fetch + verify the WOULD-BE channel's manifest and report what it
/// carries. Deliberately does NOT go through OmtaRuntime::probe_for_update:
/// the updater short-circuits to a pending bundle without fetching a new
/// candidate (codex review Q7), which would report the pending version as
/// if the candidate carried it. Manifest-only: no bundle download, no
/// staging, nothing persisted.
#[derive(Clone, serde::Serialize)]
struct OmtaChannelProbe {
    manifest_url: String,
    latest_version: String,
    pubkey_fingerprint: String,
}

#[tauri::command]
async fn omta_update_channel_validate(
    _app: tauri::AppHandle,
    manifest_url: Option<String>,
    pubkey_b64: Option<String>,
    allow_http: Option<bool>,
) -> Result<OmtaChannelProbe, String> {
    let current = current_omta_update_config()?;
    // Candidate pin resolution matches the SAVE path's effective semantics
    // (codex review round-2 #03): absent OR blank keeps the CURRENT pin —
    // the omta channel's protocol has no "reset to builtin" gesture, so
    // blank must not silently verify against a different key than the one
    // a save would keep. Only an explicit key probes a different root.
    let pin_b64 = match pubkey_b64.as_deref() {
        None => current.pinned_pubkey_b64.clone(),
        Some(raw) if raw.trim().is_empty() => current.pinned_pubkey_b64.clone(),
        Some(raw) => Some(shell_config::normalize_omtn_update_pubkey(raw)?.0),
    };
    let manifest_url = match manifest_url.as_deref() {
        None => current.manifest_url.clone().unwrap_or_default(),
        Some(raw) if raw.trim().is_empty() => DEFAULT_OMTA_MANIFEST_URL.to_string(),
        Some(raw) => raw.trim().to_string(),
    };
    let allow_http = allow_http.unwrap_or(current.allow_http);
    // Route the candidate through the SAME validator the save path uses —
    // scheme/credentials/fragment rules and the pin chain are then
    // identical, so a URL that validates can also be saved (round-2 #04:
    // a URL accepted here but rejected by save is a trap for the user).
    let validated = omtn_shell::validate_update_config(
        omtn_shell::OmtaUpdateConfig {
            update_enabled: true,
            manifest_url: Some(manifest_url),
            allow_http,
            pinned_pubkey_b64: pin_b64,
        },
        None,
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    let pin = decode_pin_b64(
        validated
            .pinned_pubkey_b64
            .as_deref()
            .ok_or("no pin key resolved — enter a pin key")?,
    )?;
    let fingerprint = omtn_pin_fingerprint(&pin);
    let url = validated.manifest_url.clone().unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        omta_updater::http::assert_url_allowed(&url, omta_updater::http::UrlPolicy { allow_http })
            .map_err(|e| e.to_string())?;
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(30))
            // HTTPS-only redirects with a hop cap — the updater's transport
            // rejects an https→http downgrade, so the probe must too, else
            // it would pass candidates the real update path refuses (and
            // leak a plaintext request on the way; round-2 #05).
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
        // #3: the probe must see the channel the same way the update path
        // does — apply the same egress decision or the probe could pass a
        // candidate the proxied update fetch then cannot reach.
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
        // Same cap class the installer applies to metadata documents.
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

fn resolve_omtn_catalog_urls_for_version(
    catalog_url: &str,
    version: &str,
) -> Result<(String, Vec<String>), String> {
    let target = omt_common::metainfo::requested_version(version)?;
    let trimmed = catalog_url.split(['?', '#']).next().unwrap_or(catalog_url);
    let (base, file) = trimmed
        .rsplit_once('/')
        .ok_or_else(|| "invalid omtn catalog URL".to_string())?;
    let channel = omt_common::metainfo::release_channel_for_version(base, &target)?;
    if channel != base {
        return Ok((target, vec![format!("{channel}/{file}")]));
    }
    let mut candidates = Vec::new();
    if file == "metainfo.json" {
        candidates.push(format!("{base}/metainfo-v{target}.json"));
        if !base.ends_with("/dist") {
            candidates.push(format!("{base}/dist/metainfo-v{target}.json"));
        }
    }
    candidates.push(trimmed.to_string());
    Ok((target, candidates))
}

fn current_omtn_version(app: &tauri::AppHandle) -> String {
    match option_env!("OMT_OMTN_VERSION") {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => app.package_info().version.to_string(),
    }
}

/// "Check now": fetch + verify the signed catalog, compare the train version
/// against THIS build's package version (or `OMT_OMTN_VERSION` for pre-release
/// builds). When `version` is supplied (developer mode), fetch and verify that
/// exact signed release's catalog (`metainfo-v<ver>.json` or
/// `releases/download/v<ver>/metainfo.json`). Notify-only — never downloads.
#[tauri::command]
async fn omtn_update_check_now(
    app: tauri::AppHandle,
    version: Option<String>,
) -> Result<OmtnUpdateCheckStatus, String> {
    let current_version = current_omtn_version(&app);
    let cfg = read_config();
    let catalog_url = shell_config::omtn_update_catalog_url_from_value(&cfg).to_string();
    let catalog_configured = shell_config::omtn_update_catalog_url_configured_from_value(&cfg);
    let target_version = version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    tauri::async_runtime::spawn_blocking(move || {
        let pin = effective_omtn_release_pin(&cfg)?;
        let egress = crate::proxy_config::egress_for_updater(); // #3 §4
        let (used_catalog_url, metainfo) = if let Some(raw_target) = target_version.as_deref() {
            let (target, candidates) = resolve_omtn_catalog_urls_for_version(&catalog_url, raw_target)?;
            let mut found = None;
            let mut last_err = None;
            for candidate in &candidates {
                match installer::fetch_and_verify_metainfo(candidate, &pin, &egress) {
                    Ok(meta) => {
                        if meta.project_version == target {
                            found = Some((candidate.clone(), meta));
                            break;
                        }
                        last_err = Some(format!(
                            "requested omtn {target}, signed catalog offers {}",
                            meta.project_version
                        ));
                    }
                    Err(err) if err.contains("404") => {
                        last_err = Some(err);
                    }
                    Err(err) => return Err(err),
                }
            }
            match found {
                Some(pair) => pair,
                None => {
                    return Err(last_err.unwrap_or_else(|| {
                        format!("signed catalog for omtn {target} not found")
                    }))
                }
            }
        } else {
            let meta = installer::fetch_and_verify_metainfo(&catalog_url, &pin, &egress)?;
            (catalog_url.clone(), meta)
        };
        let latest_version = metainfo.project_version.clone();
        let state = if is_newer_train_version(&latest_version, &current_version) {
            "update_available"
        } else {
            "up_to_date"
        };
        let platform_artifact = current_platform_artifact(&metainfo, &used_catalog_url);
        Ok(OmtnUpdateCheckStatus {
            state: state.to_string(),
            current_version,
            latest_version,
            // Custom channels have no known download page — empty string,
            // the page tells the user to fetch the update from their own
            // source (codex review P2#11: the raw metainfo URL is NOT a
            // download page).
            download_url: if catalog_configured {
                String::new()
            } else {
                OMTN_UPDATE_DOWNLOAD_PAGE.to_string()
            },
            platform_artifact,
            catalog_url: Some(used_catalog_url),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn omtn_store_update_check(
    app: tauri::AppHandle,
) -> Result<omtn_store_update::StoreUpdateCheckStatus, String> {
    if !cfg!(feature = "app-store") {
        return Err("not a store-managed build".to_string());
    }
    let current_version = current_omtn_version(&app);
    let client = omta_updater::http::apply_egress_async(
        omtn_store_update::client_builder(),
        &crate::proxy_config::egress_for_updater(),
    )
    .map_err(|error| error.to_string())?
    .build()
    .map_err(|error| format!("store check http client build failed: {error}"))?;
    omtn_store_update::check_store_update(
        omtn_store_update::StoreKind::AppleAppStore,
        &current_version,
        &client,
    )
    .await
}

/// Hot-swap a downloaded (pending) omta at runtime: same activation the
/// startup path performs, invoked by omta's "switch now" prompt after an
/// update finishes downloading. Other open omta windows reload into the new
/// bundle, and the caller reloads once the IPC reply reaches it. The watchdog
/// reloads those windows again if the bundle rolls back.
/// Returns activated=false when there is nothing pending to activate.
#[tauri::command]
async fn omta_update_activate_now(
    runtime: tauri::State<'_, omtn_shell::OmtaRuntime>,
    window: tauri::WebviewWindow,
) -> Result<bool, String> {
    // Activation must re-verify against the CURRENT stored config, not the
    // boot-time snapshot: a user who saves their channel pin after launch
    // would otherwise activate with no pin at all and quarantine the bundle
    // they just downloaded (2026-11-09 field report). Mirrors the android
    // command's read_effective_activation_pin — fail-closed on an
    // unreadable/corrupt config (codex round-3 P1-2).
    let pin_b64 =
        tauri::async_runtime::spawn_blocking(|| activation_pin_at(config_path().as_deref()))
            .await
            .map_err(|error| error.to_string())?;
    let activate_runtime = runtime.inner().clone();
    let activated =
        tauri::async_runtime::spawn_blocking(move || activate_runtime.activate_now(pin_b64.as_deref()))
            .await
            .map_err(|error| error.to_string())?
        .inspect_err(|error| {
            // F6: a failed swap (e.g. AV/indexer holding a lock across the
            // pending/ renames) strands the state in Swapping until restart —
            // the reason must be findable in logs.
            tracing::error!("omta hot-swap activation failed: {error}");
        })?;
    if let Some(window_generation) = activated {
        let app_handle = window.app_handle().clone();
        let rollback_app = app_handle.clone();
        omtn_shell::spawn_omta_health_watchdog(
            runtime.inner(),
            shell_config::bundled_web_assets_version(),
            window_generation,
            OMTA_HEALTH_CHECK_DEADLINE_SECS,
            // Hot swap always leaves active/ present; a missing dir here would
            // mean swap corruption — recover like android does.
            true,
            move || reload_omta_windows(&rollback_app, None),
        );
        reload_omta_windows(&app_handle, Some(window.label()));
    }
    Ok(activated.is_some())
}

// Async + spawn_blocking: a sync command runs on the MAIN thread, and the
// retry loop below sleeps while the state lock is held elsewhere —
// check_for_update holds it across the whole network download, so a sync
// version here froze every window's UI until the download finished.
#[tauri::command]
async fn omta_ready(
    // Injected by tauri (never sent by the page): the WebView reporting ready.
    // mark_ready only accepts a health check the REPORTING window itself can
    // prove (its own ledger record), so a fallback page cannot borrow another
    // page's — or another window's — active serve.
    window: tauri::WebviewWindow,
    version: String,
) -> Result<bool, String> {
    if !valid_omta_version(&version) {
        omtn_shell::diag_log(
            "ready_invalid",
            &format!("version={version} reporter={}", window.label()),
        );
        return Err("invalid omta version".to_string());
    }
    // mark_ready is a try_lock tri-state: during a hot swap (or a concurrent
    // download) the state lock is held and the boot-time ready would be
    // silently dropped, dooming a perfectly good bundle to watchdog
    // quarantine. Retry (on the blocking pool, main thread untouched) only
    // while Locked; if the health check is still pending after that, tell
    // the page (false) so it re-sends.
    if cfg!(feature = "app-store") {
        return Ok(version == shell_config::bundled_web_assets_version());
    }
    let runtime = window.state::<omtn_shell::OmtaRuntime>().inner().clone();
    // Page-level binding (codex round-3/round-4 review): the health check may
    // only be committed with the reporting window's OWN serve evidence, and
    // the evidence is snapshotted ONCE here — at receive time. Handing the
    // same ReadyReport to every retry below means a report the updater lock
    // makes wait cannot pick up a record a later load earned (a navigation,
    // or a recycled window label).
    let report = runtime.capture_ready_report(window.label());
    tauri::async_runtime::spawn_blocking(move || {
        for _ in 0..20 {
            match runtime.mark_ready(&version, Some(&report))? {
                omtn_shell::ReadyOutcome::Committed(rotated_pin) => {
                    if let Some(rotated_pin) = rotated_pin {
                        let _guard = omta_config_write_lock();
                        let current = current_omta_update_config()?;
                        // Rewrite ONLY the pin. The URL must keep its stored
                        // shape — a derived channel re-persisted here would
                        // freeze the default the moment a rotation lands.
                        let stored_snapshot = read_config();
                        let validated = omtn_shell::validate_update_config(
                            omtn_shell::OmtaUpdateConfig {
                                update_enabled: current.update_enabled,
                                manifest_url: stored_snapshot["omta_manifest_url"]
                                    .as_str()
                                    .map(str::to_string),
                                allow_http: current.allow_http,
                                pinned_pubkey_b64: Some(rotated_pin),
                            },
                            None,
                            BUILTIN_OMTA_PUBKEY_B64,
                        )?;
                        let mut stored = read_config();
                        write_omta_update_config_to_value(&mut stored, &validated);
                        write_config(&stored)?;
                    }
                    tracing::info!(version, "omta reported ready");
                    return Ok(true);
                }
                omtn_shell::ReadyOutcome::NotHealthCheck => {
                    tracing::debug!(version, "omta ready: health check already settled");
                    return Ok(true);
                }
                omtn_shell::ReadyOutcome::SuppressedFallbackServe => {
                    // gitea#19 follow-up: the report did not come from a page
                    // served from active/ — nothing to commit. `true` stands
                    // the page down (re-sending cannot change the answer);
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

/// First-run onboarding (empty registry, no profile yet) is the ONLY case
/// where an unbound window may read the legacy default store. Once any
/// profile exists, an unbound window is a bug or a half-deleted profile and
/// must not borrow default's URL/identity (issue #18 review P1-3).
fn unbound_window_may_use_legacy_default(app: &tauri::AppHandle) -> bool {
    app.state::<ProfilesState>()
        .snapshot()
        .profiles
        .is_empty()
}

#[tauri::command]
async fn onboarding_is_complete(window: tauri::WebviewWindow) -> Result<bool, String> {
    if let Some(profile) = window_profile(&window) {
        return Ok(profile.direct_device.is_some() || !profile.web_base_url.is_empty());
    }
    if !unbound_window_may_use_legacy_default(window.app_handle()) {
        return Err("window is not bound to an active profile".to_string());
    }
    let profile_id = DEFAULT_PROFILE_ID.to_string();
    Ok(resolve_saved_web_base_url_for(&profile_id)?.is_some())
}

#[tauri::command]
async fn onboarding_get_server_url(window: tauri::WebviewWindow) -> Result<Option<String>, String> {
    if let Some(profile) = window_profile(&window) {
        return Ok(profile.direct_device.is_none().then_some(profile.web_base_url));
    }
    if !unbound_window_may_use_legacy_default(window.app_handle()) {
        return Err("window is not bound to an active profile".to_string());
    }
    Ok(configured_api_base_url_for(DEFAULT_PROFILE_ID))
}

/// Issue #182 follow-up, narrowed 2026-09-04: only the authorize-pubkey
/// intent still routes through the native confirm window — it re-roots a
/// trust anchor (a device public key becomes trusted), the #178 red-line
/// class. Rename intents sign directly (omta is trusted as an
/// OTA-verified bundle; the omta-level gesture red line still pins which
/// page paths submit renames). AUTH-challenge and rekey payloads carry no
/// intent domain tag and skip this gate (they are the automatic E2E
/// protocol and must stay silent).
async fn gate_sensitive_intent_sign(app: &tauri::AppHandle, data: &[u8]) -> Result<(), String> {
    let summary = omt_common::identity_sign_gate::describe_authorize_pubkey_intent(data);
    // existing/incoming must both be Some and unequal: a None `existing` hits
    // prepare's first-set exemption (Ok(None) = apply without asking) for
    // kinds not in FIRST_SET_CONFIRM_KINDS, and the ok_or_else would turn
    // that into a hard error on every call — the gate would never open its
    // window at all. "identity" never equals the marker, so every intent
    // signature gets its own confirmation.
    let token = confirm_store()
        .prepare(
            Some("identity"),
            "identity-intent-sign",
            omtn_confirm::ConfirmRequest {
                kind: "identity-intent-sign".to_string(),
                title: "nc_identity_sign_title".to_string(),
                message: "nc_identity_sign_message".to_string(),
                fields: vec![omtn_confirm::ConfirmField {
                    label: "nc_identity_sign_content".to_string(),
                    value_is_key: summary.is_none(),
                    value: summary.unwrap_or_else(|| "nc_identity_unrecognized".to_string()),
                }],
            },
            serde_json::json!({ "return_path": "terminal.html" }),
        )?
        .ok_or_else(|| "identity intent signing requires confirmation".to_string())?;
    let rx = confirm_store().attach_waiter(&token)?;
    set_active_confirm_token(Some(token.clone()));
    open_sensitive_confirm_window(app, &token)?;
    wait_for_confirm_decision(app, rx, "identity intent signing declined").await
}

pub(crate) fn confirm_store() -> &'static omtn_confirm::ConfirmStore {
    static STORE: std::sync::OnceLock<omtn_confirm::ConfirmStore> = std::sync::OnceLock::new();
    STORE.get_or_init(omtn_confirm::ConfirmStore::new)
}

/// Native confirmation window for sensitive changes (issue #128). The token
/// lives only in native memory and this window's URL — the invoking page never
/// sees it, so injected page JS cannot approve its own change.
///
/// `WebviewUrl::App` (like the admin window / main-window `onboarding.html?cdp=1`)
/// keeps the page on the app's own asset origin — http://tauri.localhost on
/// Windows, tauri://localhost on macOS — so the confirm page can invoke and
/// never touches the network.
pub(crate) fn open_sensitive_confirm_window(
    app: &tauri::AppHandle,
    token: &str,
) -> Result<(), String> {
    // Reuse a live confirm window by navigating it to the new token instead of
    // close+rebuild: rebuilding fires a Destroyed event that cannot be told
    // apart from a user close, which would deny the NEW pending confirmation
    // (the caller sets the active token before opening). The replaced
    // pending simply expires.
    let (native_theme, bg_color) = initial_window_theme_and_bg();
    let theme_name = initial_theme_name();
    if let Some(existing) = app.get_webview_window("sensitive-confirm") {
        let _ = existing.set_background_color(Some(bg_color));
        let _ = existing.set_theme(Some(native_theme));
        let _ = existing.eval(format!(
            "try{{localStorage.setItem('theme',{});}}catch(_){{}}location.replace('native-confirm.html?token={token}')",
            serde_json::json!(theme_name)
        ));
        let _ = existing.set_always_on_top(true);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    let theme_init = format!(
        "try{{localStorage.setItem('theme',{});}}catch(_){{}}",
        serde_json::json!(theme_name)
    );
    let mut wb = tauri::WebviewWindowBuilder::new(
        app,
        "sensitive-confirm",
        tauri::WebviewUrl::App(format!("native-confirm.html?token={token}").into()),
    )
    .title("Confirm change — Oh My Term")
    .background_color(bg_color)
    .theme(Some(native_theme))
    .visible(false)
    .initialization_script(theme_init)
    .disable_drag_drop_handler()
    // 480×380 clipped multi-field prompts (the SSH install authorization
    // carries 8 fields): the deny/approve row fell below the fold on macOS
    // and the fixed window could not scroll to it comfortably (gitea #9).
    // Bigger default + resizable with the old size as the floor; the page
    // keeps the action row pinned to the card bottom regardless.
    .inner_size(560.0, 520.0)
    .resizable(true)
    .min_inner_size(420.0, 320.0)
    .minimizable(false)
    // Keep the prompt locked above the main window: a click back into the
    // terminal must not bury the decision dialog behind it (it is small
    // enough that users lost it).
    .always_on_top(true)
    .on_page_load(|window, payload| {
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            let _ = window.show();
            let _ = window.set_focus();
        }
    })
    .on_navigation(|nav_url| {
        if !allows_local_app_navigation(nav_url) {
            tracing::warn!("sensitive-confirm blocked navigation to: {nav_url}");
            return false;
        }
        true
    });
    // Dedicated store (issue #18 review P1-7): the confirm page must not
    // share localStorage/IndexedDB with the default business profile.
    wb = wb.data_directory(native_surface_data_dir(app, "_confirm")?);
    #[cfg(target_os = "macos")]
    {
        wb = wb.data_store_identifier(profile_data_store_identifier("_confirm"));
    }
    let proxy_args = crate::proxy_config::webview_browser_args(); // #3 §0a-5
    let window = if proxy_args.is_empty() {
        wb.build()
    } else {
        wb.additional_browser_args(&proxy_args).build()
    }
    .map_err(|e| e.to_string())?;
    schedule_popup_reveal_fallback(window);
    Ok(())
}

/// The token currently displayed by the sensitive-confirm window, so a
/// window-destroyed event without a decision can deny the pending change
/// instead of leaving the gated command parked until timeout.
fn active_confirm_token_cell() -> &'static std::sync::Mutex<Option<String>> {
    static ACTIVE: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
        std::sync::OnceLock::new();
    ACTIVE.get_or_init(|| std::sync::Mutex::new(None))
}

pub(crate) fn set_active_confirm_token(token: Option<String>) {
    // Only ONE confirmation owns the native window at a time. Replacing the
    // token must also REVOKE the old pending: otherwise its parked command
    // keeps a live ticket that a late approval can still apply while the
    // user is looking at (and deciding on) a different change.
    let previous = {
        let mut cell = active_confirm_token_cell().lock().unwrap();
        std::mem::replace(&mut *cell, token)
    };
    if let Some(previous) = previous {
        if let Ok(Some(resolved)) = confirm_store().resolve(&previous, false) {
            resolved.report(Err(
                "confirmation was replaced by a newer request".to_string()
            ));
        }
    }
}

fn deny_active_confirm_token() {
    let token = active_confirm_token_cell().lock().unwrap().take();
    if let Some(token) = token {
        if let Ok(Some(resolved)) = confirm_store().resolve(&token, false) {
            resolved.report(Err("confirmation window closed".to_string()));
        }
    }
}

/// True when `token` is the one the live confirm window is showing. Resolve
/// must only clear the active token / close the window when they match —
/// otherwise a straggler resolve for a REPLACED pending (window reused via
/// location.replace) would clear the new pending's active token and close its
/// confirmation surface.
fn is_active_confirm_token(token: &str) -> bool {
    active_confirm_token_cell()
        .lock()
        .unwrap()
        .as_deref()
        .is_some_and(|active| active == token)
}

/// Apply an approved server-root change (called from native_confirm_resolve).
fn apply_confirmed_server_url(payload: &serde_json::Value) -> Result<(), String> {
    let url = payload["url"]
        .as_str()
        .ok_or_else(|| "missing url in pending server change".to_string())?;
    let validated = shell_config::normalize_web_base_url(url, cfg!(debug_assertions))?;
    let previous = read_web_base_url();
    write_web_base_url(&validated)?;
    tracing::info!(
        from = %previous.unwrap_or_default(),
        to = %validated,
        "omtn: server root changed via native confirmation"
    );
    Ok(())
}

/// Apply an approved omta update-channel change (pin rotation included).
fn apply_confirmed_update_config(
    payload: &serde_json::Value,
) -> Result<omtn_shell::OmtaUpdateConfigView, String> {
    // Serialized against the direct-apply path so a racing ungated save
    // cannot interleave with the just-approved channel change.
    let _guard = omta_config_write_lock();
    let config: omtn_shell::OmtaUpdateConfig =
        serde_json::from_value(payload.clone()).map_err(|e| e.to_string())?;
    let current = current_omta_update_config()?;
    let previous_pin = current.pinned_pubkey_b64.clone();
    let validated = omtn_shell::validate_update_config(
        config,
        current.pinned_pubkey_b64.as_deref(),
        BUILTIN_OMTA_PUBKEY_B64,
    )?;
    let mut stored = read_config();
    write_omta_update_config_to_value(&mut stored, &validated);
    write_config(&stored)?;
    tracing::info!(
        from_pin = %previous_pin.unwrap_or_default(),
        to_pin = %validated.pinned_pubkey_b64.clone().unwrap_or_default(),
        "omtn: omta update channel changed via native confirmation"
    );
    Ok(validated)
}

#[tauri::command]
async fn native_confirm_lookup(token: String) -> Result<Option<omtn_confirm::ConfirmView>, String> {
    // Never serve a replaced ticket's contents: the window only displays the
    // currently active one.
    if !is_active_confirm_token(&token) {
        return Ok(None);
    }
    Ok(confirm_store().lookup(&token))
}

#[tauri::command]
async fn native_confirm_resolve(
    app: tauri::AppHandle,
    token: String,
    approve: bool,
    remember: Option<bool>,
) -> Result<(), String> {
    // A resolve is only valid for the ticket the native window is CURRENTLY
    // showing. Checked before consuming, so a straggler cannot burn a token
    // it no longer owns (the replacement path already denied it anyway).
    if !is_active_confirm_token(&token) {
        return Err("confirmation is no longer active".to_string());
    }
    let resolved = confirm_store().resolve(&token, approve)?;
    let owns_window = is_active_confirm_token(&token);
    if let Some(resolved) = resolved {
        if owns_window {
            set_active_confirm_token(None);
        }
        // Apply BEFORE reporting: an apply failure must surface as a failure
        // to the parked gated command, not a phantom success.
        // Issue #18: a ticket prepared for a profile that has since been
        // deleted/tombstoned must not write into a purged store. Kinds that
        // create/delete a profile carry the id but are exempt; every other
        // profile-scoped payload is checked against the live registry.
        let target_profile = resolved
            .payload
            .get("profileId")
            .or_else(|| resolved.payload.get("profile_id"))
            .and_then(|value| value.as_str());
        // profile-create is the one kind whose target does not exist YET;
        // every other profile-scoped payload must name a live profile.
        let target_active = resolved.kind == "profile-create"
            || target_profile.is_none_or(|profile_id| {
            app.state::<ProfilesState>().snapshot().profiles.iter().any(|profile| {
                profile.id == profile_id
                    && profile.lifecycle_state == LifecycleState::Active
            })
        });
        let applied = if resolved.approved {
            if !target_active {
                Err("the target profile is no longer active".to_string())
            } else {
            match resolved.kind.as_str() {
                "server-url-change" => apply_confirmed_server_url(&resolved.payload),
                #[cfg(not(feature = "app-store"))]
                "omta-update-channel-change" => {
                    apply_confirmed_update_config(&resolved.payload).map(|_| ())
                }
                // Sources rewrite: the omtn self-update channel's own
                // gate — same class as the omta one above.
                #[cfg(not(feature = "app-store"))]
                "omtn-update-channel-change" => {
                    apply_confirmed_omtn_update_source(&resolved.payload)
                }
                #[cfg(not(feature = "app-store"))]
                "mirror-update-channel-change" => {
                    apply_confirmed_mirror_channel(&resolved.payload)
                }
                // Nothing to apply here: the gated sign_with_identity call
                // is parked in gate_sensitive_intent_sign holding the exact
                // payload the user approved — reporting success wakes it and
                // it signs those bytes. Unlike android's approval-slot
                // model there is no re-invocation, so no slot to arm.
                "identity-intent-sign" => Ok(()),
                // omt agent (§5.1): applying the approved secret set/remove
                // is owned by the agent module (store file + locking).
                "agent-secret-store" => {
                    agent::apply_confirmed_secret_change(&resolved.payload).await
                }
                // omt agent (§5.2): applying the approved grant add/remove.
                "agent-fs-grant" => agent::apply_confirmed_fs_change(&resolved.payload).await,
                // omt agent (§5.3): applying the approved registry add/remove.
                #[cfg(feature = "agent-mcp")]
                "agent-mcp-server" => agent::apply_confirmed_mcp_change(&resolved.payload).await,
                // #227 B1: persist the approved {path, pubkey} binding (or
                // clear it) and drop the cached identity.
                // Issue #18: proxy changes are the profile's egress
                // boundary and pass the native gate like other sensitive
                // changes.
                "proxy-config-change" => proxy_config::apply_confirmed_proxy_change(&app, &resolved.payload),
                "identity-key-path-change" => {
                    let state = app.state::<IdentityState>();
                    identity::apply_confirmed_identity_key_path(&state, &resolved.payload)
                }
                // gitea#5 B2-a: apply the approved per-device binding change
                // (set/clear/default) — state-guarded, version-bumping.
                "identity-device-binding-change" => {
                    identity::apply_confirmed_binding_change(&resolved.payload)
                }
                // gitea oh-my-term#5 (SSH install): the gated call is parked
                // holding the exact context the user approved — reporting
                // success wakes it and it proceeds with that context. No
                // side effect to apply in the resolver (identity-intent-sign
                // pattern). The foreign-key variant (#16 W5-02) only differs
                // in what the confirm showed; same parked-context flow.
                "ssh-hostkey-trust" | "ssh-install-authorize"
                | "ssh-install-authorize-foreign-key" | "ssh-hostkey-remove" => Ok(()),
                // Issue #18: the trusted switcher asked for a new server
                // profile; the user approved the exact name + URL shown.
                "local-omtc-setup" => Ok(()),
                "profile-create" => apply_confirmed_profile_create(&app, &resolved.payload),
                "profile-delete" => {
                    apply_confirmed_profile_delete(&app, &resolved.payload).await
                }
                // gitea #19: peer-transfer confirmations only gate a live
                // decision. The connection thread is parked in
                // `native_confirm` and proceeds with the bytes it showed;
                // the pairing store is written by the engine itself.
                "peer-file-accept" if remember == Some(true) => {
                    peer::remember_confirmed_receive(&app, &resolved.payload)
                }
                "peer-pair-trust" | "peer-file-accept" | "peer-file-send"
                | "peer-pair-remove" | "peer-file-receive-always" => Ok(()),
                other => Err(format!("unknown confirmation kind: {other}")),
            }
            }
        } else {
            Ok(())
        };
        // The parked gated command learns the outcome through the confirm
        // channel itself: Ok(true) = applied, Ok(false) = declined, Err =
        // approved but the apply refused — the structured error travels
        // in-channel, so two racing confirmations can never read each
        // other's failure reason and a late apply cannot strand state in a
        // side table (codex review round 3, finding 9).
        resolved.report(applied.clone());
        applied?;
    }
    if owns_window {
        if let Some(window) = app.get_webview_window("sensitive-confirm") {
            let _ = window.close();
        }
    }
    Ok(())
}

/// Shared waiter for the desktop flows that park a command on a sensitive
/// confirmation. The channel carries the decision AND the apply's structured
/// error, so an approved-but-refused change surfaces its real error code
/// (contract §1.4) instead of a generic decline.
pub(crate) async fn wait_for_confirm_decision(
    app: &tauri::AppHandle,
    rx: tokio::sync::oneshot::Receiver<std::result::Result<bool, String>>,
    declined_msg: &str,
) -> Result<(), String> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(omtn_confirm::CONFIRM_TIMEOUT_SECS.saturating_sub(5)),
        rx,
    )
    .await
    {
        Ok(Ok(Ok(true))) => Ok(()),
        Ok(Ok(Ok(false))) => Err(declined_msg.to_string()),
        Ok(Ok(Err(apply_err))) => Err(apply_err),
        Ok(Err(_)) => Err("confirmation closed without a decision".to_string()),
        Err(_) => {
            set_active_confirm_token(None);
            if let Some(window) = app.get_webview_window("sensitive-confirm") {
                let _ = window.close();
            }
            Err("confirmation timed out".to_string())
        }
    }
}

#[tauri::command]
async fn onboarding_validate_server_url(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    url: String,
    alias: Option<String>,
) -> Result<(), String> {
    // onboarding.html first verifies /api/v1/version through WebView fetch so
    // Windows system proxy/certificate settings are honored. Native code owns
    // the final HTTPS normalization and persistence boundary.
    let validated = shell_config::normalize_web_base_url(&url, cfg!(debug_assertions))?;
    let profile_name = alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 128 && !s.chars().any(char::is_control))
        .unwrap_or("Default")
        .to_string();
    let profile_id = match window_profile_id(&window) {
        Some(id) => id,
        None if unbound_window_may_use_legacy_default(&app) => {
            DEFAULT_PROFILE_ID.to_string()
        }
        None => return Err("window is not bound to an active profile".to_string()),
    };
    let state = app.state::<ProfilesState>();
    let registry = state.snapshot();
    if let Some(profile) = find_profile(&registry, &profile_id) {
        // Invariant 1 (issue #18): a profile's API root is immutable. An
        // injected page must not be able to re-point an existing profile —
        // that is exactly the "new server silently inherits old JWT / keys /
        // TOFU" path. Connecting elsewhere means creating a new profile.
        if profile.web_base_url != validated {
            return Err(
                "this server profile is already bound to a different address; \
                 use Switch Server to add the new address as a new profile"
                    .to_string(),
            );
        }
        return write_web_base_url_for(&profile_id, &validated);
    }
    if !registry.profiles.is_empty() {
        return Err("this window is not bound to a profile; open Switch Server".to_string());
    }
    let (new_profile_id, new_storage_mode) = allocate_profile_id(&registry);
    // The only silent-creation path is the 0 → 1 bootstrap (issue #18 §6.1):
    // no profile ever existed and no URL was ever trusted. Everything else
    // re-roots a trust anchor and must pass the native confirmation gate.
    if omtn_profiles::create_requires_confirm(&registry) {
        let token = confirm_store().prepare_forced(
            omtn_confirm::ConfirmRequest {
                kind: "profile-create".to_string(),
                title: "nc_profile_create_title".to_string(),
                message: "nc_profile_create_message".to_string(),
                fields: vec![
                    omtn_confirm::ConfirmField {
                        label: "nc_profile_name".to_string(),
                        value: profile_name.clone(),
                        value_is_key: false,
                    },
                    omtn_confirm::ConfirmField {
                        label: "nc_server_new".to_string(),
                        value: validated.clone(),
                        value_is_key: false,
                    },
                ],
            },
            serde_json::json!({
                "profile_id": new_profile_id,
                "name": profile_name,
                "url": validated,
                "storage_mode": new_storage_mode,
            }),
        )?;
        let rx = confirm_store().attach_waiter(&token)?;
        set_active_confirm_token(Some(token.clone()));
        open_sensitive_confirm_window(&app, &token)?;
        wait_for_confirm_decision(&app, rx, "profile creation declined").await?;
        if new_profile_id != DEFAULT_PROFILE_ID {
            create_terminal_window(&app, &new_profile_id, None, false, None, None, false, false)?;
            let _ = window.close();
        }
        return Ok(());
    }
    apply_confirmed_profile_create(
        &app,
        &serde_json::json!({
            "profile_id": new_profile_id,
            "name": profile_name,
            "url": validated,
            "storage_mode": new_storage_mode,
        }),
    )?;
    if new_profile_id != DEFAULT_PROFILE_ID {
        create_terminal_window(&app, &new_profile_id, None, false, None, None, false, false)?;
        let _ = window.close();
    }
    Ok(())
}

/// Apply an approved (or first-run) profile creation. The registry entry and
/// the profile's own `web_base_url` are written in one step; the registry is
/// the authority, the config copy feeds CSP / ws_proxy / OAuth / proxy.
fn apply_confirmed_profile_create(
    app: &tauri::AppHandle,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let profile_id = payload["profile_id"]
        .as_str()
        .ok_or_else(|| "missing profile_id".to_string())?;
    let name = payload["name"]
        .as_str()
        .ok_or_else(|| "missing profile name".to_string())?;
    let storage_mode = match payload["storage_mode"].as_str() {
        Some("default_legacy") => StorageMode::DefaultLegacy,
        Some("webview_partition") | None => StorageMode::WebviewPartition,
        Some(other) => return Err(format!("unsupported storage mode {other}")),
    };
    if profile_id == DEFAULT_PROFILE_ID && storage_mode != StorageMode::DefaultLegacy {
        return Err("the default profile must use legacy storage".to_string());
    }
    if profile_id != DEFAULT_PROFILE_ID
        && should_use_legacy_default(&app.state::<ProfilesState>().snapshot())
    {
        return Err("the first profile must be the legacy default".to_string());
    }
    // One creation transaction (issue #18 review P1-11): revalidate the
    // registry (bootstrap eligibility, id uniqueness, capacity) under the
    // lifecycle lock, then stage the config copy, then commit the registry.
    // A failed commit restores the previous config bytes, so a losing
    // concurrent bootstrap cannot leave its URL behind.
    let state = app.state::<ProfilesState>();
    let _lifecycle = state.lifecycle.lock().unwrap();
    if state.pending_account.lock().unwrap().is_some() {
        return Err("finish or close the current profile sign-in first".into());
    }
    if !payload["direct_device"].is_null() {
        let device = serde_json::from_value(payload["direct_device"].clone())
            .map_err(|e| e.to_string())?;
        state.mutate(|reg| {
            omtn_profiles::add_direct_profile(
                reg, profile_id.to_string(), name, device, storage_mode, now_unix(),
            )?;
            reg.bootstrap_completed = true;
            Ok(())
        })?;
        // If "main" was opened against an empty registry (e.g. after deleting all
        // previous profiles, so bootstrap_completed was already true and the new
        // direct device received a non-default profile_id), rebind "main" to the
        // newly active profile so identity commands keep resolving cleanly.
        let updated = state.snapshot();
        if state
            .binding("main")
            .is_some_and(|b| b.role == WindowRole::Terminal && find_profile(&updated, &b.profile_id).is_none())
        {
            state.bind_window("main", profile_id, WindowRole::Terminal);
        }
        emit_to_window(app, "main", "workspace-profiles-changed", serde_json::json!({}));
        return Ok(());
    }
    let raw_url = payload["url"]
        .as_str()
        .ok_or_else(|| "missing profile url".to_string())?;
    let url = shell_config::normalize_web_base_url(raw_url, cfg!(debug_assertions))?;
    // Pre-validate on a snapshot so a rejected create never touches the
    // config; the actual commit below re-applies against the CURRENT
    // registry (inside `mutate`), so a concurrent rename/update cannot be
    // rolled back by this stale copy.
    let mut probe = state.snapshot();
    let profile = omtn_profiles::add_profile(
        &mut probe,
        profile_id.to_string(),
        name,
        &url,
        storage_mode,
        now_unix(),
    )?;
    probe.bootstrap_completed = true;
    omtn_profiles::validate_registry(&probe)?;
    if payload["defer_account"].as_bool() == Some(true) {
        *state.pending_account.lock().unwrap() = Some(profile);
        return Ok(());
    }

    let config_path_for_rollback = config_path_for_profile(profile_id);
    let previous_config = config_path_for_rollback
        .as_deref()
        .filter(|path| path.exists())
        .map(|path| crate::read_config_at(Some(path)));
    write_web_base_url_for(profile_id, &url)?;
    let committed = state.mutate(|reg| {
        let profile = omtn_profiles::add_profile(
            reg,
            profile_id.to_string(),
            name,
            &url,
            storage_mode,
            now_unix(),
        )?;
        reg.bootstrap_completed = true;
        Ok(profile)
    });
    if let Err(error) = committed {
        match previous_config {
            Some(previous) => {
                let _ = write_config_for_profile(profile_id, &previous);
            }
            None => {
                if let Some(path) = config_path_for_rollback {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        return Err(error);
    }
    tracing::info!(profile = %profile.id, url = %url, "omtn: profile created");
    Ok(())
}

/// Return the user to the connection form with the cached omts URL preserved
/// (?edit=1 pre-fills it instead of clearing). Invoked by the omta "modify
/// connection" entry in Settings, and mirrors what the tray "Change omts URL"
/// item does. Without ?edit=1 the desktop boot path re-opens the terminal when
/// onboarding is already complete, so the user could never actually reach the
/// form to change the URL.
#[tauri::command]
fn omtn_reconfigure(window: tauri::WebviewWindow) -> Result<(), String> {
    // Navigate the CALLER, never a hard-coded "main": with two profiles open,
    // the other window's settings entry must not repaint this profile.
    let target = url::Url::parse(&onboarding_edit_app_url()).map_err(|e| e.to_string())?;
    window.navigate(target).map_err(|e| e.to_string())
}

#[tauri::command]
fn shell_set_window_title(
    app: tauri::AppHandle,
    window: tauri::Window,
    title: String,
) -> Result<(), String> {
    // Remember what the page wants so renames can recompose it, then apply
    // the composed title (profile context + page label). The renderer must
    // never be able to erase the profile context by syncing document.title.
    let label = window.label().to_string();
    let state = app.state::<ProfilesState>();
    state.set_renderer_title(&label, &title);
    let registry = state.snapshot();
    let composed = match state.binding(&label) {
        Some(binding) => {
            let profile = find_profile(&registry, &binding.profile_id);
            match binding.role {
                WindowRole::Terminal => {
                    let base = compose_window_title(&registry, profile, false, &title);
                    if label.starts_with("terminal-agent-") && !base.starts_with("Osan — ") {
                        format!("Osan — {base}")
                    } else {
                        base
                    }
                }
                WindowRole::Admin => compose_window_title(&registry, profile, true, &title),
                _ => normalize_window_title(&title).to_string(),
            }
        }
        None => normalize_window_title(&title).to_string(),
    };
    window.set_title(&composed).map_err(|e| e.to_string())
}

/// Apply the renderer's current palette to the invoking desktop webview.
///
/// Tauri owns the platform-specific window and webview calls here. Linux and
/// macOS expose the theme as an application-wide setting; Windows applies it
/// to this webview window. The command remains optional so older omtn builds
/// can keep rendering the palette entirely in omta.
static LAST_THEME_DARK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub(crate) fn initial_theme_name() -> &'static str {
    match LAST_THEME_DARK.load(std::sync::atomic::Ordering::Relaxed) {
        2 => "light",
        _ => "dark",
    }
}

pub(crate) fn initial_window_theme_and_bg() -> (tauri::Theme, tauri::utils::config::Color) {
    match LAST_THEME_DARK.load(std::sync::atomic::Ordering::Relaxed) {
        2 => (
            tauri::Theme::Light,
            tauri::utils::config::Color(243, 245, 244, 255),
        ),
        _ => (
            tauri::Theme::Dark,
            tauri::utils::config::Color(12, 14, 20, 255),
        ),
    }
}

pub(crate) fn schedule_popup_reveal_fallback(window: tauri::WebviewWindow) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if !window.is_visible().unwrap_or(true) {
            let _ = window.show();
            let _ = window.set_focus();
        }
    });
}

#[tauri::command]
fn omtn_set_theme(
    window: tauri::WebviewWindow,
    dark: bool,
    background: String,
    foreground: String,
    accent: String,
) -> Result<(), String> {
    let theme = omtn_theme::ThemeRequest::parse(dark, &background, &foreground, &accent)?;
    if window.label() == "main" || window.label().starts_with("terminal-") {
        LAST_THEME_DARK.store(
            if theme.dark { 1 } else { 2 },
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let background = tauri::utils::config::Color(
        theme.background.red,
        theme.background.green,
        theme.background.blue,
        255,
    );
    window
        .set_background_color(Some(background))
        .map_err(|error| format!("set webview background color failed: {error}"))?;
    window
        .set_theme(Some(if theme.dark {
            tauri::utils::Theme::Dark
        } else {
            tauri::utils::Theme::Light
        }))
        .map_err(|error| format!("set webview theme failed: {error}"))
}

#[tauri::command]
async fn open_oauth_window(
    window: tauri::WebviewWindow,
    url: String,
    callback_url: String,
    state: String,
) -> Result<(), String> {
    let app = window.app_handle().clone();
    let profile = require_window_profile(&window)?;
    let caller_label = window.label().to_string();
    let oauth_label = format!("oauth-{}", profile.id);
    // Close only THIS profile's previous popup; another profile's sign-in
    // must not be killed by a second window. `close()` is asynchronous on
    // macOS/WebKit: the label stays registered until the Destroyed event, so
    // rebuilding immediately used to fail with "a webview with label
    // oauth-<profile> already exists". Wait (bounded) for the old window to
    // be gone before building the replacement.
    if let Some(w) = app.get_webview_window(&oauth_label) {
        // `destroy()` (unlike `close()`) skips CloseRequested handlers; an
        // IdP popup has no unsaved state to negotiate.
        let _ = w.destroy();
        for _ in 0..200 {
            if app.get_webview_window(&oauth_label).is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        if app.get_webview_window(&oauth_label).is_some() {
            return Err("the previous sign-in window is still closing — try again".to_string());
        }
    }
    let parsed: url::Url = url.parse().map_err(|e: url::ParseError| e.to_string())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err("OAuth authorization URL must use HTTPS".to_string());
    }
    let authorization_origin = parsed.origin().ascii_serialization();
    let expected_callback: url::Url = callback_url
        .parse()
        .map_err(|e: url::ParseError| e.to_string())?;
    if expected_callback.scheme() != "https"
        || expected_callback.host_str().is_none()
        || !expected_callback.username().is_empty()
        || expected_callback.password().is_some()
        || expected_callback.query().is_some()
        || expected_callback.fragment().is_some()
    {
        return Err("invalid OAuth callback URL".to_string());
    }
    if state.len() != 64 || !state.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid OAuth state".to_string());
    }
    let saved_base: url::Url = profile
        .web_base_url
        .parse()
        .map_err(|_| "invalid profile server URL".to_string())?;
    let is_private_callback = expected_callback.host_str() == Some("tauri.localhost")
        && expected_callback.path().starts_with("/oauth-callback/");
    let is_shared_callback =
        expected_callback.origin() == saved_base.origin()
            && url_under_mount(&expected_callback, &saved_base);
    if !is_private_callback && !is_shared_callback {
        return Err("OAuth callback URL does not match the configured server".to_string());
    }

    let nav_app = app.clone();
    let nav_callback = expected_callback.clone();
    let nav_state = state.clone();
    let nav_authorization_origin = authorization_origin.clone();
    let nav_caller_label = caller_label.clone();
    let nav_oauth_label = oauth_label.clone();
    let bootstrap_url = url::Url::parse("about:blank").expect("valid OAuth bootstrap URL");
    let oauth_wb =
        tauri::WebviewWindowBuilder::new(&app, &oauth_label, tauri::WebviewUrl::External(bootstrap_url))
            .title("Sign In — Oh My Term")
            .disable_drag_drop_handler()
            .inner_size(500.0, 700.0)
            .on_navigation(move |nav_url| {
                match oauth_navigation_action(
                    nav_url,
                    &nav_callback,
                    &nav_state,
                    &nav_authorization_origin,
                ) {
                    OAuthNavigationAction::Callback {
                        code,
                        state,
                        error,
                        message,
                    } => {
                        let payload = OAuthCallbackPayload {
                            code,
                            state,
                            error,
                            message,
                        };
                        // Deliver to the window that started THIS sign-in —
                        // not to a hard-coded "main" that may belong to a
                        // different profile.
                        crate::emit_to_window(
                            &nav_app,
                            nav_caller_label.as_str(),
                            "oauth-callback",
                            payload,
                        );
                        if let Some(w) = nav_app.get_webview_window(&nav_oauth_label) {
                            let _ = w.close();
                        }
                        false
                    }
                    OAuthNavigationAction::Allow => true,
                    OAuthNavigationAction::Block => {
                        tracing::warn!("OAuth popup blocked navigation to: {}", nav_url);
                        false
                    }
                }
            });
    // Same lifecycle boundary as the other window builders: the profile
    // cannot be tombstoned/purged between the ACTIVE re-check and the bind.
    let profiles_state = app.state::<ProfilesState>();
    let lifecycle = profiles_state.lifecycle.lock().unwrap();
    let profile = require_window_profile(&window)?;
    let proxy_args = crate::proxy_config::webview_browser_args_for_profile(&profile.id); // #3 §0a-5
    let mut oauth_wb = oauth_wb;
    if let Some(dir) = profile_webview_data_dir(&app, &profile)? {
        oauth_wb = oauth_wb.data_directory(dir);
    }
    #[cfg(target_os = "macos")]
    if profile.id != DEFAULT_PROFILE_ID {
        oauth_wb = oauth_wb.data_store_identifier(profile_data_store_identifier(&profile.id));
    }
    let oauth_window = if proxy_args.is_empty() {
        oauth_wb.build()
    } else {
        oauth_wb.additional_browser_args(&proxy_args).build()
    };
    let oauth_window = match oauth_window {
        Ok(window) => window,
        Err(error) => return Err(error.to_string()),
    };
    // Record AFTER a successful build: a failed build must not leave args
    // that later get/restart checks would attribute to a window that never
    // existed (and a reused label must not be overwritten early).
    crate::proxy_config::note_window_webview_args(&oauth_label, &proxy_args);
    profiles_state.bind_window(&oauth_label, &profile.id, WindowRole::OAuth);
    drop(lifecycle);
    if let Err(error) = configure_windows_oauth_callback_filter(
        &oauth_window,
        app.clone(),
        expected_callback,
        state,
        authorization_origin,
        caller_label.clone(),
        oauth_label.clone(),
    )
    .await
    {
        let _ = oauth_window.close();
        return Err(error);
    }
    if let Err(error) = oauth_window.navigate(parsed) {
        let _ = oauth_window.close();
        return Err(error.to_string());
    }
    Ok(())
}

#[tauri::command]
async fn close_oauth_window(window: tauri::WebviewWindow) -> Result<(), String> {
    let app = window.app_handle().clone();
    let Some(profile_id) = window_profile_id(&window) else {
        return Ok(());
    };
    if let Some(w) = app.get_webview_window(&format!("oauth-{profile_id}")) {
        w.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
async fn open_admin_window(window: tauri::WebviewWindow) -> Result<(), String> {
    let profile = require_window_profile(&window)?;
    if multi_profile_supported() {
        return show_profile_picker(window.app_handle(), true, None);
    }
    show_admin_window(window.app_handle(), &profile.id)
}

#[tauri::command]
async fn profile_open_admin(window: tauri::WebviewWindow, profile_id: String) -> Result<(), String> {
    if window.label() != "profile-admin-picker" {
        return Err("profile_open_admin is restricted to the Admin profile picker".to_string());
    }
    show_admin_window(window.app_handle(), &profile_id)?;
    window.close().map_err(|error| error.to_string())
}

fn show_admin_window(app: &tauri::AppHandle, profile_id: &str) -> Result<(), String> {
    // The admin window loads the LOCAL omta-loader/admin.html (same
    // frontendDist as the main window). omtn never loads remote omta pages.
    // Within one profile the windows share a WebView partition, so admin.html
    // opens already authenticated; another profile gets its OWN admin window
    // (`admin-<profile>`) on its own partition.
    let state = app.state::<ProfilesState>();
    let _lifecycle = state.lifecycle.lock().unwrap();
    let registry = state.snapshot();
    let profile = find_profile(&registry, profile_id)
        .ok_or_else(|| format!("profile {profile_id} is not active"))?;
    if profile.direct_device.is_some() {
        return Err("this device profile has no omts Admin page".into());
    }
    let label = format!("admin-{profile_id}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.eval("location.replace('admin.html')");
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    // Bind BEFORE any page script can run (issue #18 review): building with
    // admin.html directly let the loader's first IPC race the binding, and an
    // unbound window fell back to default-profile reads. A blank bootstrap
    // plus navigate-after-bind makes the first business IPC always bound.
    let admin_title = profile_window_title(&registry, Some(profile), true);
    let bootstrap_url = url::Url::parse("about:blank").expect("valid admin bootstrap URL");
    let admin_url_js = serde_json::to_string(&profile.web_base_url).map_err(|e| e.to_string())?;
    let init_script = format!(
        "{}\nwindow.__omtAdminServerUrl = {admin_url_js};",
        desktop_shell_init_script(Some(profile)),
    );
    let (native_theme, bg_color) = initial_window_theme_and_bg();
    let admin_wb = tauri::WebviewWindowBuilder::new(
        app,
        &label,
        tauri::WebviewUrl::External(bootstrap_url),
    )
    .title(admin_title)
    .background_color(bg_color)
    .theme(Some(native_theme))
    .disable_drag_drop_handler()
    .inner_size(1280.0, 860.0)
    .min_inner_size(900.0, 640.0)
    .initialization_script(init_script)
    .on_navigation(|nav_url| {
        if !allows_local_app_navigation(nav_url) {
            tracing::warn!("admin blocked navigation to: {nav_url}");
            return false;
        }
        true
    });
    let proxy_args = crate::proxy_config::webview_browser_args_for_profile(&profile.id); // #3 §0a-5
    let mut built = if proxy_args.is_empty() {
        admin_wb
    } else {
        admin_wb.additional_browser_args(&proxy_args)
    };
    if let Some(dir) = profile_webview_data_dir(app, profile)? {
        built = built.data_directory(dir);
    }
    #[cfg(target_os = "macos")]
    if profile.id != DEFAULT_PROFILE_ID {
        built = built.data_store_identifier(profile_data_store_identifier(&profile.id));
    }
    let window = built.build().map_err(|error| error.to_string())?;
    crate::proxy_config::note_window_webview_args(&label, &proxy_args);
    state.bind_window(&label, &profile.id, WindowRole::Admin);
    let admin_url = url::Url::parse(admin_app_url()).expect("valid admin app URL");
    if let Err(error) = window.navigate(admin_url) {
        // The binding is already in place; close rather than leave a blank
        // window that could be mistaken for a loaded admin surface.
        let _ = window.close();
        return Err(error.to_string());
    }
    Ok(())
}

/// Additional terminal windows get process-unique "terminal-N" labels.
/// Labels are never reused: a reused label would make a late `Destroyed`
/// event (or an in-flight build failure) act on another profile's window.
fn next_terminal_window_label(app: &tauri::AppHandle) -> String {
    use std::sync::atomic::Ordering;
    let n = app
        .state::<ProfilesState>()
        .next_terminal_seq
        .fetch_add(1, Ordering::Relaxed);
    format!("terminal-{n}")
}

fn valid_session_id(session_id: &str) -> bool {
    let mut parts = session_id.split('~');
    let mut count = 0usize;
    for part in &mut parts {
        count += 1;
        if count > 3
            || part.is_empty()
            || part.len() > 128
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return false;
        }
    }
    count > 0
}

fn valid_split_layout_id(id: &str) -> bool {
    id == "legacy" || (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn split_window_layout(label: &str) -> Option<&str> {
    let suffix = label.strip_prefix("terminal-split-")?;
    Some(suffix.split_once('-').map_or("legacy", |(_, id)| id))
}

fn split_windows_path(profile_id: &str) -> Option<std::path::PathBuf> {
    profile_state_dir(profile_id).map(|dir| dir.join("split-windows.json"))
}

struct SplitWindowHistory {
    previous: Option<Vec<String>>,
    // The first layout can run in an existing terminal window with a normal label.
    current: Vec<(String, String)>,
}

impl SplitWindowHistory {
    fn from_disk(path: Option<&std::path::Path>) -> Self {
        let saved = read_config_at(path);
        let previous = serde_json::from_value::<Vec<String>>(saved["layouts"].clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|id| valid_split_layout_id(id))
            .collect();
        Self {
            previous: Some(previous),
            current: Vec::new(),
        }
    }

    fn layout(&self, label: &str) -> Option<&str> {
        self.current
            .iter()
            .find(|(window, _)| window == label)
            .map(|(_, id)| id.as_str())
    }

    fn layouts(&self) -> Vec<String> {
        self.current.iter().map(|(_, id)| id.clone()).collect()
    }

    fn update(&mut self, label: &str, layout: Option<&str>) -> bool {
        if self.layout(label) == layout {
            return false;
        }
        self.current.retain(|(window, _)| window != label);
        if let Some(id) = layout {
            self.current.push((label.to_string(), id.to_string()));
        }
        true
    }

    fn save(&self, path: Option<&std::path::Path>) -> Result<(), String> {
        write_config_at(path, &serde_json::json!({ "layouts": self.layouts() }))
    }
}

fn track_split_window(app: &tauri::AppHandle, label: &str, open: bool) {
    if !is_terminal_window(label) || (open && split_window_layout(label).is_none()) {
        return;
    }
    let state = app.state::<ProfilesState>();
    let Some(binding) = state.binding(label) else {
        return;
    };
    let path = split_windows_path(&binding.profile_id);
    let mut profiles = state.split_windows.lock().unwrap();
    let history = profiles
        .entry(binding.profile_id)
        .or_insert_with(|| SplitWindowHistory::from_disk(path.as_deref()));
    let layout = if open { split_window_layout(label) } else { None };
    if !history.update(label, layout) {
        return;
    }
    // Persist at the topology change: native quit paths need not deliver
    // one last event while all window handles are still available.
    if let Err(error) = history.save(path.as_deref()) {
        tracing::warn!(%error, "could not save Split View windows");
    }
}

#[derive(serde::Serialize)]
struct SplitWindowState {
    current: Vec<String>,
    previous: Option<Vec<String>>,
    startup_layout_supported: bool,
    startup_layout: Option<String>,
    restored_window_state: bool,
    restored_main_layout: Option<String>,
}

#[tauri::command]
fn split_window_state(
    window: tauri::WebviewWindow,
    restore: Option<bool>,
    startup_layout: Option<String>,
) -> Result<SplitWindowState, String> {
    let profile = require_window_profile(&window)?;
    let state = window.app_handle().state::<ProfilesState>();
    let _lifecycle = startup_layout.as_ref().map(|_| state.lifecycle.lock().unwrap());
    let path = split_windows_path(&profile.id);
    let label = window.label();
    let can_bind_layout = is_terminal_window(label) && split_window_layout(label).is_none();
    let mut profiles = state.split_windows.lock().unwrap();
    let history = profiles
        .entry(profile.id.clone())
        .or_insert_with(|| SplitWindowHistory::from_disk(path.as_deref()));
    if let Some(id) = startup_layout.as_deref() {
        let invalid_id = !id.is_empty() && !valid_split_layout_id(id);
        let already_open = history.current.iter().any(|(other, layout)| other != label && layout == id);
        if !can_bind_layout || invalid_id || already_open {
            return Err("cannot bind a Split View layout to this window".to_string());
        }
        if history.update(label, (!id.is_empty()).then_some(id)) {
            if let Err(error) = history.save(path.as_deref()) {
                tracing::warn!(%error, "could not save Split View windows");
            }
            drop(profiles);
            #[cfg(target_os = "macos")]
            mac_window_state::persist_live(window.app_handle());
            let mut profiles = state.split_windows.lock().unwrap();
            let history = profiles
                .entry(profile.id.clone())
                .or_insert_with(|| SplitWindowHistory::from_disk(path.as_deref()));
            let previous = if restore == Some(true) && can_bind_layout {
                history.previous.take()
            } else {
                None
            };
            #[cfg(target_os = "macos")]
            let (restored_window_state, restored_main_layout) = {
                let windows = window.app_handle().state::<mac_window_state::WindowState>();
                let saved = (label == "main").then(|| windows.main_for_profile(&profile.id)).flatten();
                (saved.is_some(), saved.and_then(|entry| entry.split_layout))
            };
            #[cfg(not(target_os = "macos"))]
            let (restored_window_state, restored_main_layout) = (false, None);
            return Ok(SplitWindowState {
                current: history.layouts(),
                previous,
                startup_layout_supported: can_bind_layout,
                startup_layout: history.layout(label).filter(|_| can_bind_layout).map(str::to_owned),
                restored_window_state,
                restored_main_layout,
            });
        }
    }
    let previous = if restore == Some(true) && can_bind_layout {
        history.previous.take()
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let (restored_window_state, restored_main_layout) = {
        let windows = window.app_handle().state::<mac_window_state::WindowState>();
        let saved = (label == "main").then(|| windows.main_for_profile(&profile.id)).flatten();
        (saved.is_some(), saved.and_then(|entry| entry.split_layout))
    };
    #[cfg(not(target_os = "macos"))]
    let (restored_window_state, restored_main_layout) = (false, None);
    Ok(SplitWindowState {
        current: history.layouts(),
        previous,
        startup_layout_supported: can_bind_layout,
        startup_layout: history.layout(label).filter(|_| can_bind_layout).map(str::to_owned),
        restored_window_state,
        restored_main_layout,
    })
}

/// Debug visibility for extra terminal windows under --cdp-port: they get a
/// SECOND debugging port (main + 1) on their own default user-data folder.
/// They must NOT share the main window's isolated CDP data directory — a
/// second WebView2 controller attaching to the same folder hangs (observed:
/// extra window stuck on the loader 100% of the time).
const CDP_EXTRA_WINDOW_DEBUG_PORT_OFFSET: u16 = 1;

fn cdp_window_opts() -> Option<String> {
    static OPTS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    OPTS.get_or_init(|| {
        let port = std::env::args()
            .position(|a| a == "--cdp-port")
            .and_then(|i| std::env::args().nth(i + 1))
            .and_then(|s| s.parse().ok())?;
        Some(cdp_browser_args(port))
    })
    .clone()
}

/// Open an additional terminal window (omta multi-window). The window loads
/// the same local onboarding loader entry as the main window; onboarding is
/// already complete, and the loader + onboarding entry forward the query
/// string, so an optional `session_id` reaches `terminal.html?session=<id>`
/// and omta connects straight to that session. Windows share the app origin
/// (localStorage JWT carries over); each runs an independent omta instance
/// with its own relay connections.
#[allow(clippy::too_many_arguments)]
fn create_terminal_window(
    app: &tauri::AppHandle,
    profile_id: &str,
    session_id: Option<&str>,
    split: bool,
    split_layout: Option<&str>,
    restored_label: Option<&str>,
    sign_in: bool,
    agent: bool,
) -> Result<(), String> {
    // Bind + build under the lifecycle lock: deletion cannot tombstone this
    // profile between the ACTIVE re-check and the binding, and no window can
    // appear after deletion's "no windows left" check.
    let state = app.state::<ProfilesState>();
    let _lifecycle = state.lifecycle.lock().unwrap();
    let profile = find_profile(&state.snapshot(), profile_id)
        .filter(|profile| profile.lifecycle_state == LifecycleState::Active)
        .cloned()
        .or_else(|| {
            if !sign_in { return None; }
            state.pending_account.lock().unwrap().as_ref()
                .filter(|draft| draft.id == profile_id).cloned()
        })
        .ok_or_else(|| format!("profile {profile_id} is not active"))?;
    let profile = &profile;
    let pending = sign_in && find_profile(&state.snapshot(), profile_id).is_none();
    if pending {
        if let Some(existing) = state.pending_account_window.lock().unwrap().as_ref()
            .and_then(|label| app.get_webview_window(label))
        {
            existing.show().map_err(|error| error.to_string())?;
            return existing.set_focus().map_err(|error| error.to_string());
        }
    }
    let mut path = terminal_app_path(None);
    let mut fixed_label: Option<String> = None;
    if sign_in {
        path.push_str("?profileLogin=1");
    } else if agent {
        let agent_label = format!("terminal-agent-{}", profile.id);
        if let Some(window) = app.get_webview_window(&agent_label) {
            window.show().map_err(|error| error.to_string())?;
            let _ = window.unminimize();
            emit_to_window(app, &agent_label, "omt-show-agent", serde_json::json!({}));
            return window.set_focus().map_err(|error| error.to_string());
        }
        path.push_str("?agent=1");
        fixed_label = Some(agent_label);
    } else if split {
        if split_layout.is_some_and(|id| !valid_split_layout_id(id)) {
            return Err("invalid split layout ID".to_string());
        }
        let existing = state.split_windows.lock().unwrap().get(profile_id).and_then(|history| {
            history.current.iter()
                .filter(|(_, layout)| split_layout.is_none_or(|id| id == layout))
                .find_map(|(label, _)| app.get_webview_window(label))
        });
        if let Some(window) = existing {
            window.show().map_err(|error| error.to_string())?;
            let _ = window.unminimize();
            return window.set_focus().map_err(|error| error.to_string());
        }
        path.push_str("?split=1");
        if let Some(id) = split_layout {
            path.push_str("&splitLayout=");
            path.push_str(id);
        }
    } else if restored_label.is_some() {
        path.push_str("?restoreNormal=1");
    } else if let Some(session_id) = session_id {
        // Spliced into a URL query: restrict the charset so a hostile page
        // cannot inject extra parameters (e.g. `reset=1`, which onboarding
        // treats as a stored-URL wipe).
        if !valid_session_id(session_id) {
            return Err("invalid session id".to_string());
        }
        path.push_str("?session=");
        path.push_str(session_id);
    }
    let mut label = fixed_label
        .or_else(|| restored_label.map(str::to_owned))
        .unwrap_or_else(|| next_terminal_window_label(app));
    if sign_in {
        label = label.replacen("terminal-", "terminal-login-", 1);
    } else if split {
        label = label.replacen("terminal-", "terminal-split-", 1);
        if let Some(id) = split_layout {
            label.push('-');
            label.push_str(id);
        }
    }
    if pending {
        *state.pending_account_window.lock().unwrap() = Some(label.clone());
    }
    app.state::<ProfilesState>()
        .bind_window(&label, &profile.id, WindowRole::Terminal);
    let base_title = profile_window_title(
        &app.state::<ProfilesState>().snapshot(),
        Some(profile),
        false,
    );
    let title = if agent {
        format!("Osan — {base_title}")
    } else {
        base_title
    };
    let (initial_width, initial_height) = remembered_terminal_size(app);
    let (native_theme, bg_color) = initial_window_theme_and_bg();
    let mut wb = tauri::WebviewWindowBuilder::new(
        app,
        &label,
        tauri::WebviewUrl::App(path.into()),
    )
    .title(title)
    .background_color(bg_color)
    .theme(Some(native_theme))
    .disable_drag_drop_handler()
    .inner_size(initial_width, initial_height)
    .min_inner_size(800.0, 600.0)
    .initialization_script(desktop_shell_init_script(Some(profile)))
    .on_navigation(|nav_url| {
        if !allows_local_app_navigation(nav_url) {
            tracing::warn!("terminal window blocked navigation to: {nav_url}");
            return false;
        }
        true
    });
    #[cfg(target_os = "macos")]
    let saved_window = mac_window_state::placement(
        app, &label, &profile.id, if split { Some(split_layout.unwrap_or("legacy")) } else { None },
    );
    #[cfg(target_os = "macos")]
    {
        if !agent {
            wb = workspace_title_bar(wb);
        }
        wb = mac_window_state::apply_placement(wb, saved_window.as_ref());
    }
    if pending {
        wb = wb.initialization_script("window.__OMT_NEW_PROFILE__ = true;");
    }
    wb = wb.initialization_script(format!(
        "window.__OMT_WINDOW_LABEL__ = {};",
        serde_json::json!(label)
    ));
    if !split {
        wb = wb.initialization_script(format!(
            "window.__OMT_NORMAL_WINDOW__ = {};",
            serde_json::json!(label)
        ));
    }
    if let Some(dir) = profile_webview_data_dir(app, profile)? {
        // Under --cdp-port Windows WebView2 hangs when two controllers attach
        // to the same user-data folder, so each debug window gets its own
        // sibling directory. Production builds never take this branch.
        let dir = if cdp_window_opts().is_some() {
            dir.with_file_name(format!("webview-cdp-{label}"))
        } else {
            dir
        };
        wb = wb.data_directory(dir);
    }
    #[cfg(target_os = "macos")]
    if profile.id != DEFAULT_PROFILE_ID {
        wb = wb.data_store_identifier(profile_data_store_identifier(&profile.id));
    }
    let proxy_args = crate::proxy_config::webview_browser_args_for_profile(&profile.id); // #3 §0a-5
    let mut extra_args = proxy_args.clone();
    if let Some(main_args) = cdp_window_opts() {
        let port = main_args
            .rsplit('=')
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .map(|p| p + CDP_EXTRA_WINDOW_DEBUG_PORT_OFFSET)
            .unwrap_or(9223);
        extra_args = if extra_args.is_empty() {
            format!("--remote-debugging-port={port}")
        } else {
            format!("{extra_args} --remote-debugging-port={port}")
        };
    }
    if !extra_args.is_empty() {
        wb = wb.additional_browser_args(&extra_args);
    }
    let window = match wb.build() {
        Ok(window) => window,
        Err(error) => {
            app.state::<ProfilesState>().forget_window(&label);
            if pending {
                state.pending_account_window.lock().unwrap().take();
            }
            return Err(error.to_string());
        }
    };
    crate::proxy_config::note_window_webview_args(&label, &proxy_args);
    track_split_window(app, &label, true);
    configure_windows_webview(&window);
    #[cfg(target_os = "macos")]
    {
        mac_window_state::track_new_window(&window, saved_window.as_ref());
        mac_window_state::persist_live(app);
    }
    if restored_label.is_none() && !window.is_fullscreen().unwrap_or(false) {
        let _ = window.set_focus();
    }
    // This window may be the second profile: every existing business window
    // must switch to the profile-prefixed title now.
    let registry = app.state::<ProfilesState>().snapshot();
    refresh_window_titles(app, &registry);
    Ok(())
}

#[tauri::command]
async fn open_terminal_window(
    window: tauri::WebviewWindow,
    session_id: Option<String>,
    split: Option<bool>,
    locate: Option<bool>,
    split_layout: Option<String>,
    agent: Option<bool>,
) -> Result<(), String> {
    // Same-profile new window: the caller's profile is inherited, never
    // chosen by the page.
    let profile = require_window_profile(&window)?;
    if locate == Some(true) {
        let sid = session_id.as_deref().filter(|id| valid_session_id(id))
            .ok_or_else(|| "invalid session id".to_string())?;
        let label = ws_proxy::terminal_owner(&profile.id, sid)
            .ok_or_else(|| "session is no longer attached".to_string())?;
        let target = window.app_handle().get_webview_window(&label)
            .ok_or_else(|| "session window closed".to_string())?;
        target.show().map_err(|error| error.to_string())?;
        let _ = target.unminimize();
        return target.set_focus().map_err(|error| error.to_string());
    }
    create_terminal_window(
        window.app_handle(), &profile.id, session_id.as_deref(), split.unwrap_or(false),
        split_layout.as_deref(), None, false, agent.unwrap_or(false),
    )
}

/// Switcher-only: open a window for an explicitly chosen profile. The ACL
/// restricts this command to the trusted `profile-switcher` window; the label
/// check is defense in depth.
#[tauri::command]
async fn profile_open_window(
    window: tauri::WebviewWindow,
    profile_id: String,
    session_id: Option<String>,
) -> Result<(), String> {
    if window.label() != "profile-switcher" {
        return Err("profile_open_window is restricted to the profile switcher".to_string());
    }
    if !multi_profile_supported() {
        return Err("multiple profiles are not supported on this macOS version".to_string());
    }
    let app = window.app_handle().clone();
    let registry = app.state::<ProfilesState>().snapshot();
    let state = app.state::<ProfilesState>();
    let pending = state.pending_account.lock().unwrap().as_ref()
        .filter(|draft| draft.id == profile_id).cloned();
    let profile = find_profile(&registry, &profile_id).or(pending.as_ref())
        .ok_or("profile is no longer active")?;
    if profile.direct_device.is_none()
        && (pending.is_some() || workspace_auth(&profile.id).is_err())
    {
        if let Err(error) = create_terminal_window(&app, &profile_id, None, false, None, None, true, false) {
            if pending.is_some() {
                state.pending_account.lock().unwrap().take();
            }
            return Err(error);
        }
    } else if let Some(main) = app.get_webview_window("main").filter(|_| session_id.is_none())
    {
        let on_onboarding = main
            .url()
            .ok()
            .is_some_and(|url| url.path().ends_with("/onboarding.html"));
        if on_onboarding || (profile.id == DEFAULT_PROFILE_ID && registry.profiles.len() == 1 && profile.direct_device.is_some()) {
            app.state::<ProfilesState>().bind_window("main", &profile_id, WindowRole::Terminal);
            let target = url::Url::parse(&format!(
                "{}/terminal.html",
                onboarding_app_url().trim_end_matches("/onboarding.html").trim_end_matches('/')
            ))
            .map_err(|error| error.to_string())?;
            main.navigate(target).map_err(|error| error.to_string())?;
        }
        emit_to_window(&app, "main", "workspace-profiles-changed", serde_json::json!({}));
        main.show().map_err(|error| error.to_string())?;
        main.set_focus().map_err(|error| error.to_string())?;
    } else {
        create_terminal_window(&app, &profile_id, session_id.as_deref(), false, None, None, false, false)?;
    }
    if let Err(error) = window.close() {
        tracing::warn!(%error, "could not close the server list after opening a terminal window");
    }
    Ok(())
}

#[tauri::command]
async fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let parsed = validate_external_url(&url)?;
    #[allow(deprecated)]
    app.shell()
        .open(parsed.as_str(), None)
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// omtn = mechanism, omta = policy for the global show/hide hotkey: omta
/// owns the accelerator string (and its default-off policy) in its own
/// storage and pushes the effective value here. omtn registers exactly
/// what it is told, keeps nothing persistent, and toggles the main window
/// when the hotkey fires — visible+focused hides it, anything else shows
/// and focuses it.
#[derive(Default)]
struct GlobalShortcutState {
    current: std::sync::Mutex<Option<tauri_plugin_global_shortcut::Shortcut>>,
}

fn toggle_main_window_visibility(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let visible = window.is_visible().unwrap_or(true);
        let focused = window.is_focused().unwrap_or(false);
        if visible && focused {
            let _ = window.hide();
            #[cfg(target_os = "macos")]
            mac_window_state::mark_hidden(app, "main");
        } else {
            // A minimized window reports visible-but-unfocused; show/focus
            // alone do not restore it on Windows (the hotkey would appear
            // dead), so unminimize first.
            let _ = window.unminimize();
            #[cfg(target_os = "macos")]
            mac_window_state::mark_shown(app, "main");
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

#[tauri::command]
fn set_global_shortcut(
    app: tauri::AppHandle,
    state: tauri::State<'_, GlobalShortcutState>,
    accelerator: Option<String>,
) -> Result<(), String> {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

    let manager = app.global_shortcut();
    let mut current = state
        .current
        .lock()
        .map_err(|e| format!("global shortcut state poisoned: {e}"))?;
    if let Some(previous) = current.take() {
        if let Err(e) = manager.unregister(previous) {
            tracing::warn!("unregister previous global shortcut failed: {e}");
        }
    }
    let raw = accelerator
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return Ok(());
    };
    let shortcut: tauri_plugin_global_shortcut::Shortcut = raw
        .parse()
        .map_err(|e| format!("invalid accelerator {raw:?}: {e}"))?;
    manager
        .on_shortcut(shortcut, |app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                toggle_main_window_visibility(app);
            }
        })
        .map_err(|e| format!("register global shortcut {raw:?} failed: {e}"))?;
    *current = Some(shortcut);
    Ok(())
}

#[cfg(all(feature = "app-store", feature = "agent-mcp"))]
compile_error!("Mac App Store uses --no-default-features --features app-store");

fn main() {
    #[cfg(feature = "app-store")]
    let cdp_port: Option<u16> = None;
    #[cfg(not(feature = "app-store"))]
    let cdp_port: Option<u16> = std::env::args()
        .position(|a| a == "--cdp-port")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|s| s.parse().ok());

    // Init tracing: default info; raise with RUST_LOG or OMT_DEBUG=1 for verbose
    // load/health-check logs (omtn-shell debug points). Android uses a flag file
    // in app data instead — see omtn-android setup.
    let default_filter = if std::env::var("OMT_DEBUG")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        "debug"
    } else {
        "info"
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter)),
        )
        .try_init();

    if cdp_port.is_some() {
        // Issue #178 R11: the CDP endpoint has no authentication — anything
        // that can reach the port fully controls the app (terminal sessions,
        // identity operations). Make that explicit at every debug launch.
        eprintln!(
            "CDP 调试模式：本地任意进程可控制本应用 (CDP debug mode: any local \
             process can control this app)"
        );
    }

    // issue #16 W9-04: owner-only config file, proxy credentials out of the
    // file — before any consumer reads desktop.json.
    harden_config_at_startup(
        config_path().as_deref(),
        &proxy_config::proxy_credentials_for(DEFAULT_PROFILE_ID),
    );

    tauri::Builder::default()
        // 2026-11-25 macOS incident: a second app instance briefly sharing
        // the WKWebView data store wedged its localStorage SQLite database
        // (SQLITE_BUSY, every setItem failed for hours) — create intents
        // never persisted and new sessions stayed "starting". One UI process
        // per app: a second launch focuses the running window instead.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(IdentityState::default())
        .manage(installer::InstallerState::default())
        .manage(save_file::SaveFileState::default())
        .manage(agent::AgentState::default())
        .manage(ssh_install::SshInstallState::default())
        .manage(omtn_p2p_host::HostState::new())
        .manage(peer::PeerState::default())
        .manage(std::sync::Arc::new(page_session::PageSessionState::new()))
        .manage(media_stream::MediaStreamState::default())
        .manage(GlobalShortcutState::default())
        .register_asynchronous_uri_scheme_protocol("omt-media", media_stream::handle_protocol)
        .on_window_event(|window, event| {
            // Re-sync docked Page Session windows when a parent window regains
            // focus or resizes (e.g. after returning from minimize or a macOS
            // Fullscreen Space transition).
            if matches!(
                event,
                tauri::WindowEvent::Focused(true) | tauri::WindowEvent::Resized(_)
            ) {
                page_session::reconcile_window_pages(window.app_handle(), window.label());
            }
            // Closing the confirmation window without deciding = denial —
            // never leave the gated command parked until timeout (issue #128).
            if let tauri::WindowEvent::Destroyed = event {
                if window.label() == "sensitive-confirm" {
                    deny_active_confirm_token();
                }
                if window.label() == "ssh-creds" {
                    ssh_install::deny_active_cred_request(window.app_handle());
                }
                // A destroyed wizard window takes its SSH-install sessions
                // (cached credentials) with it — the page can no longer
                // forget them itself.
                let app = window.app_handle().clone();
                app.state::<ssh_install::SshInstallState>()
                    .forget_sessions_of_window(window.label());
                // Issue #18: background work must not outlive the page that
                // owns it. WS connections close, in-flight agent HTTP
                // requests are cancelled at the driver, and staged save
                // handles are aborted (each scoped to THIS window label).
                ws_proxy::close_connections_for_window(window.label());
                app.state::<agent::AgentState>()
                    .http
                    .cancel_owner(window.label());
                save_file::abort_window_handles(
                    &app.state::<save_file::SaveFileState>(),
                    window.label(),
                );
                // Issue #19: peer transfers belong to the profile/window that
                // opened them; a closed window must not leave a listener or
                // an active transfer behind.
                peer::close_window_sessions(&app, window.label());
                page_session::close_window_pages(&app, window.label());
                app.state::<media_stream::MediaStreamState>()
                    .0
                    .close_owner(window.label());
                // issue #16 W5-11 (r3): a destroyed window's unconsumed
                // paste authorization must not survive — the gate only
                // knows the label, and the next window may reuse it.
                // (r3-f: the decision lives in a function the tests drive;
                // this closure is the production call site.)
                clipboard::revoke_paste_authorization_on_window_event(
                    clipboard::paste_gate(),
                    window.label(),
                    event,
                );
            }
        })
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                ws_proxy::close_connections_for_window(webview.label());
                if !webview.label().starts_with("page-") {
                    page_session::close_window_pages(webview.app_handle(), webview.label());
                }
                webview
                    .app_handle()
                    .state::<media_stream::MediaStreamState>()
                    .0
                    .close_owner(webview.label());
            }
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                && webview.label().starts_with("page-")
            {
                page_session::on_child_page_loaded(webview.app_handle(), webview, payload.url());
            }
            #[cfg(target_os = "macos")]
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                && is_terminal_window(webview.label())
                && webview.window().is_fullscreen().unwrap_or(false)
            {
                let _ = webview.eval("window.__omtMacFullscreen = true");
            }
            clipboard::revoke_paste_authorization_on_page_load(
                clipboard::paste_gate(),
                webview.label(),
                payload.event(),
            );
        })
        .invoke_handler(ws_proxy::wrap_invoke_handler(tauri::generate_handler![
            omta_load_entry,
            clipboard::clipboard_document_start,
            clipboard::clipboard_note_paste_key,
            clipboard::clipboard_read_image,
            clipboard::clipboard_write_text,
            clipboard::clipboard_write_image,
            clipboard::clipboard_read_text,
            native_confirm_lookup,
            native_confirm_resolve,
            #[cfg(not(feature = "app-store"))]
            omta_update_get_config,
            #[cfg(not(feature = "app-store"))]
            omta_update_set_config,
            #[cfg(not(feature = "app-store"))]
            omta_update_check,
            #[cfg(not(feature = "app-store"))]
            omta_update_version,
            #[cfg(not(feature = "app-store"))]
            omta_update_probe,
            #[cfg(not(feature = "app-store"))]
            omta_update_channel_validate,
            #[cfg(not(feature = "app-store"))]
            mirror_update_channel_set,
            #[cfg(not(feature = "app-store"))]
            omta_update_activate_now,
            omta_update_get_status,
            #[cfg(not(feature = "app-store"))]
            omtn_update_check_settings,
            #[cfg(not(feature = "app-store"))]
            omtn_update_check_set,
            #[cfg(not(feature = "app-store"))]
            omtn_update_check_now,
            #[cfg(not(feature = "app-store"))]
            omtn_update_channel_validate,
            omtn_store_update_check,
            omta_ready,
            get_identity_pubkey_ssh,
            sign_with_identity,
            get_identity_fingerprint,
            get_identity_key_info,
            identity_custom_key_pick,
            identity_custom_key_set,
            identity_custom_key_clear,
            identity_custom_key_status,
            unlock_identity,
            identity_key_registry,
            identity_device_binding_set,
            identity_device_binding_clear,
            identity_unlock_cancel,
            identity_default_key_set,
            onboarding_is_complete,
            onboarding_get_server_url,
            onboarding_validate_server_url,
            omtn_reconfigure,
            omtn_remote_debug::remote_debug_direct_start,
            omtn_remote_debug::remote_debug_direct_stop,
            omtn_remote_debug::remote_debug_direct_send,
            omtn_remote_debug::remote_debug_direct_extend,
            shell_set_window_title,
            set_global_shortcut,
            omtn_set_theme,
            open_oauth_window,
            close_oauth_window,
            open_admin_window,
            profile_open_admin,
            open_terminal_window,
            split_window_state,
            profile_current,
            profile_list,
            profile_workspace_list,
            profile_workspace_store_trust,
            profile_workspace_clear_trust,
            profile_workspace_read_trust,
            profile_workspace_update_trust,
            profile_workspace_sync,
            profile_workspace_request,
            profile_create,
            local_direct_device_add,
            local_direct_device_probe,
            local_direct_device_remove,
            local_direct_device_update,
            tailscale_probe_derp,
            tailscale_parse_derp_map,
            tailscale_local_peers,
            local_device::local_omtc_installed,
            local_device::local_omtc_add,
            profile_probe_server,
            profile_update,
            profile_set_default,
            profile_delete,
            profile_open_window,
            open_profile_switcher,
            open_external_url,
            #[cfg(not(feature = "app-store"))]
            installer::installer_metainfo_verify,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_install_probe,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_install_run,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_install_cancel,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_install_status,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_install_forget,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_known_hosts_list,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_known_hosts_remove,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_creds_submit,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_creds_cancel,
            #[cfg(not(feature = "app-store"))]
            ssh_install::ssh_creds_pick_key,
            #[cfg(not(feature = "app-store"))]
            installer::installer_download_start,
            #[cfg(not(feature = "app-store"))]
            installer::installer_download_save,
            #[cfg(not(feature = "app-store"))]
            installer::installer_download_cancel,
            #[cfg(not(feature = "app-store"))]
            installer::installer_download_reveal,
            save_file::save_file_begin,
            save_file::save_file_write,
            save_file::save_file_commit,
            save_file::save_file_commit_as,
            save_file::save_file_abort,
            save_file::save_file_open,
            save_file::save_file_reveal,
            proxy_config::proxy_config_get,
            proxy_config::proxy_config_set,
            ws_proxy::ws_proxy_open,
            ws_proxy::ws_proxy_claim,
            ws_proxy::ws_proxy_send,
            ws_proxy::ws_proxy_close,
            omtn_p2p_host::p2p_start,
            omtn_p2p_host::p2p_signal_in,
            omtn_p2p_host::p2p_send,
            omtn_p2p_host::p2p_check_path,
            omtn_p2p_host::p2p_close,
            peer::peer_service_start,
            peer::peer_service_stop,
            peer::peer_local_info,
            peer::peer_discovery_set,
            peer::peer_paired_list,
            peer::peer_connect,
            peer::peer_connect_paired,
            peer::peer_file_receive_set,
            peer::peer_saved_file_open,
            peer::peer_disconnect,
            peer::peer_send_text,
            peer::peer_send_file,
            peer::peer_unpair,
            peer::peer_refresh_cert,
            agent::agent_secret_set,
            agent::agent_secret_remove,
            agent::agent_secret_list,
            agent::agent_secret_status,
            agent::agent_http_fetch,
            agent::agent_http_cancel,
            agent::agent_fs_grant_add,
            agent::agent_fs_grant_list,
            agent::agent_fs_grant_remove,
            agent::agent_fs_read,
            agent::agent_fs_write,
            agent::agent_fs_list,
            agent::agent_fs_glob,
            agent::agent_fs_delete,
            agent::agent_local_bash,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_registry_add,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_registry_list,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_registry_remove,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_spawn,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_send,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_close,
            #[cfg(feature = "agent-mcp")]
            agent::agent_mcp_list,
            page_session::page_session_open,
            page_session::page_session_set_bounds,
            page_session::page_session_capture_backdrop,
            page_session::page_session_set_zoom,
            page_session::page_session_navigate,
            page_session::page_session_reload,
            page_session::page_session_rebuild,
            page_session::page_session_history,
            page_session::page_session_set_yolo,
            page_session::page_session_set_rules,
            page_session::page_session_inject_script,
            page_session::page_session_eject_script,
            page_session::page_session_list_scripts,
            page_session::page_session_action,
            page_session::page_session_close,
            page_session::page_session_list,
            page_session::page_session_downloads,
            page_session::page_session_read_download,
            page_session::page_session_upload_file,
            page_session::page_session_report,
            media_stream::media_stream_open,
            media_stream::media_stream_respond,
            media_stream::media_stream_close,
        ]))
        .setup(move |app| {
            omtn_network_path::start(app.handle());
            // Issue #18: load (or migrate) the profile registry BEFORE any
            // window exists, so every window creation can bind a profile and
            // resolve its own partition. A damaged registry aborts startup
            // (fail-closed) instead of silently behaving like a first run.
            let registry =
                load_or_migrate_profile_registry().map_err(std::io::Error::other)?;
            for profile in omtn_profiles::active_profiles(&registry) {
                if profile.id != DEFAULT_PROFILE_ID {
                    harden_config_at_startup(
                        config_path_for_profile(&profile.id).as_deref(),
                        &proxy_config::proxy_credentials_for(&profile.id),
                    );
                }
            }
            app.manage(ProfilesState::new(registry));
            #[cfg(target_os = "macos")]
            {
                app.manage(mac_window_state::WindowState::load());
                mac_window_state::observe_screen_transitions(app.handle());
            }
            reconcile_pending_profile_deletions(app.handle());
            let startup_registry = app.state::<ProfilesState>().snapshot();
            let mut startup_profile_id = omtn_profiles::default_profile_id(&startup_registry)
                .unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string());
            if startup_profile_id != DEFAULT_PROFILE_ID && !multi_profile_supported() {
                tracing::warn!(
                    profile = %startup_profile_id,
                    "multi-profile is unsupported on this platform; starting the default profile"
                );
                startup_profile_id = DEFAULT_PROFILE_ID.to_string();
            }
            let startup_profile = find_profile(&startup_registry, &startup_profile_id).cloned();
            // SSH-install wizard sessions keep ACCEPTED credentials in
            // memory for probe→run reuse; the sweeper bounds their idle
            // lifetime (the forget command, run terminal state and window
            // destruction are the other three exits).
            {
                let sweep_app = app.handle().clone();
                // tauri::async_runtime, NOT bare tokio::spawn: the setup
                // closure runs on the main thread outside any Tokio reactor
                // — a bare spawn panics ("no reactor running") and aborts
                // startup on EVERY desktop platform (4.3.13 launch loop).
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        sweep_app
                            .state::<ssh_install::SshInstallState>()
                            .sweep_idle_sessions();
                    }
                });
            }
            #[cfg(not(feature = "app-store"))]
            {
                let app_data_dir = app.path().app_data_dir()?;
                omtn_shell::set_diag_log_path(Some(app_data_dir.join("web/omta-diag.log")));
                // Activation-time re-verification needs the effective (possibly
                // rotated) release pin from the persisted config (issue #184 N1).
                let pinned_pubkey_b64 = current_omta_update_config()
                    .ok()
                    .and_then(|config| config.pinned_pubkey_b64);
                let runtime = omtn_shell::OmtaRuntime::initialize(
                    &app_data_dir,
                    shell_config::bundled_web_assets_version(),
                    None,
                    pinned_pubkey_b64.as_deref(),
                )
                .map_err(std::io::Error::other)?;
                // Startup activation (a pending omta left by the previous session)
                // enters HealthCheck just like a hot swap — a bad bundle would
                // white-screen until the NEXT restart without a watchdog here.
                // include_missing_active=false: never-OTA desktop users have no
                // active/ by design (embedded fallback) and must not be reloaded.
                if runtime.is_health_check().unwrap_or(false) {
                    let app_handle = app.handle().clone();
                    let window_generation = runtime.current_generation().unwrap_or(0);
                    omtn_shell::spawn_omta_health_watchdog(
                        &runtime,
                        shell_config::bundled_web_assets_version(),
                        window_generation,
                        OMTA_HEALTH_CHECK_DEADLINE_SECS,
                        false,
                        move || reload_omta_windows(&app_handle, None),
                    );
                }
                app.manage(runtime);
            }
            local_device::resume(app.handle());
            #[cfg(target_os = "macos")]
            let restored_without_main = if cdp_port.is_none()
                && mac_window_state::has_saved_windows_without_main(app.handle())
            {
                mac_window_state::restore_secondary_windows(app.handle()) > 0
            } else {
                false
            };
            #[cfg(not(target_os = "macos"))]
            let restored_without_main = false;

            if !restored_without_main {
                app.state::<ProfilesState>().bind_window(
                    "main",
                    &startup_profile_id,
                    WindowRole::Terminal,
                );
                let startup_url = tauri::WebviewUrl::App(terminal_app_path(cdp_port).into());
                let main_title =
                    profile_window_title(&startup_registry, startup_profile.as_ref(), false);
                let (initial_width, initial_height) = remembered_terminal_size(app.handle());
                let (native_theme, bg_color) = initial_window_theme_and_bg();
                let mut wb = tauri::WebviewWindowBuilder::new(app, "main", startup_url)
                    .title(main_title)
                    .background_color(bg_color)
                    .theme(Some(native_theme))
                    .disable_drag_drop_handler()
                    .inner_size(initial_width, initial_height)
                    .min_inner_size(800.0, 600.0)
                    .initialization_script("window.__OMT_NORMAL_WINDOW__ = 'main'; window.__OMT_WINDOW_LABEL__ = 'main';")
                    .initialization_script(desktop_shell_init_script(startup_profile.as_ref()))
                    .on_navigation(|nav_url| {
                        if !allows_local_app_navigation(nav_url) {
                            tracing::warn!("main window blocked navigation to: {nav_url}");
                            return false;
                        }
                        true
                    });
                #[cfg(target_os = "macos")]
                let saved_window = mac_window_state::placement(app.handle(), "main", &startup_profile_id, None);
                #[cfg(target_os = "macos")]
                {
                    wb = mac_window_state::apply_placement(workspace_title_bar(wb), saved_window.as_ref());
                }

                // WebView-leg egress (#3 §0a-5): every window build carries the
                // SAME chromium switches derived from the global proxy config
                // (windows-only effect — webview_browser_args is "" elsewhere),
                // merged with the CDP debugging switches when present.
                let mut browser_args = match startup_profile.as_ref() {
                    Some(profile) => {
                        let args = crate::proxy_config::webview_browser_args_for_profile(&profile.id);
                        crate::proxy_config::note_window_webview_args("main", &args);
                        args
                    }
                    None => {
                        // Fresh/legacy start with no profile: the window still
                        // carries the global args, so record them before the
                        // default profile appears (otherwise the first get
                        // would claim a restart that is not needed).
                        let args = crate::proxy_config::webview_browser_args();
                        crate::proxy_config::note_window_webview_args("main", &args);
                        args
                    }
                };
                // Per-window data directory, never a process-global env var: the
                // old WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS write leaked the CDP
                // port to EVERY window, including other profiles (issue #18 §5.1).
                if let Some(profile) = startup_profile.as_ref() {
                    if let Some(dir) = profile_webview_data_dir(app.handle(), profile)? {
                        wb = wb.data_directory(dir);
                    }
                    #[cfg(target_os = "macos")]
                    if profile.id != DEFAULT_PROFILE_ID {
                        wb = wb.data_store_identifier(profile_data_store_identifier(&profile.id));
                    }
                }
                if let Some(port) = cdp_port {
                    let cdp_args = cdp_browser_args(port);
                    if startup_profile.is_none() || startup_profile.as_ref().is_some_and(|p| p.storage_mode.is_legacy()) {
                        // Legacy profile (or pre-profile onboarding) keeps the
                        // dedicated CDP directory: it has no profile partition to
                        // preserve, and must not touch real user data.
                        wb = wb.data_directory(cdp_data_directory(port)?);
                    }
                    browser_args = if browser_args.is_empty() {
                        cdp_args
                    } else {
                        format!("{browser_args} {cdp_args}")
                    };
                }
                if !browser_args.is_empty() {
                    wb = wb.additional_browser_args(&browser_args);
                }

                let window = wb.build()?;
                configure_windows_webview(&window);
                #[cfg(target_os = "macos")]
                {
                    mac_window_state::track_new_window(&window, saved_window.as_ref());
                    let _ = mac_window_state::restore_secondary_windows(app.handle());
                }
            }
            #[cfg(target_os = "macos")]
            mac_window_state::finish_startup(app.handle());

            if tray_enabled() {
                let show_item = MenuItemBuilder::with_id("show", "Show").build(app)?;
                let reload_item = MenuItemBuilder::with_id("reload", "Reload").build(app)?;
                let change_url_item =
                    MenuItemBuilder::with_id("servers", "Profiles…").build(app)?;
                let quit_item = MenuItemBuilder::with_id("quit", "Quit").build(app)?;
                let menu = MenuBuilder::new(app)
                    .item(&show_item)
                    .item(&reload_item)
                    .item(&change_url_item)
                    .item(&quit_item)
                    .build()?;

                let _tray = TrayIconBuilder::new()
                    .icon(app.default_window_icon().cloned().unwrap())
                    .tooltip("Oh My Term")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id().as_ref() {
                        "show" => {
                            if let Some(window) = focused_terminal_window(app) {
                                #[cfg(target_os = "macos")]
                                mac_window_state::mark_shown(app, window.label());
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                        "reload" => {
                            if let Some(window) = focused_terminal_window(app) {
                                // Route through the page's own reload handler:
                                // omta confirms the page-state loss first
                                // (same flow as macOS Cmd+R). A plain
                                // reload() would drop live sessions silently.
                                let _ = window
                                    .eval("__omtHandleShellReload && __omtHandleShellReload()");
                            }
                        }
                        "servers" => {
                            // Cross-profile control plane lives in the
                            // trusted switcher window, never in a business
                            // page (issue #18 §2 invariant 4).
                            let app = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = open_profile_switcher(app, None).await;
                            });
                        }
                        "quit" => {
                            #[cfg(target_os = "macos")]
                            mac_window_state::save(app);
                            app.exit(0);
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let tauri::tray::TrayIconEvent::DoubleClick { .. } = event {
                            let app = tray.app_handle();
                            if let Some(window) = focused_terminal_window(app) {
                                #[cfg(target_os = "macos")]
                                mac_window_state::mark_shown(app, window.label());
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                    })
                    .build(app)?;
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(target_os = "macos")]
            if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
                mac_window_state::window_moved_or_resized(window);
            }
            #[cfg(target_os = "macos")]
            if matches!(event, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
                page_session::sync_docked_children_for_parent(window.app_handle(), window.label());
            }
            #[cfg(not(target_os = "macos"))]
            if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
                page_session::sync_docked_children_for_parent(window.app_handle(), window.label());
            }
            // Windows can be recreated with a reused label ("terminal-2"), so
            // the old binding must never outlive its window: clearing it here
            // is what makes the never-reused instance_id meaningful. But a
            // LATE Destroyed from a closed instance must not clear a newer
            // window holding the same label — only clear when it is vacant.
            if let WindowEvent::Destroyed = event {
                // Persist geometry before the binding is forgotten.
                save_terminal_size_from_window(window);
                if let Some(state) = window.app_handle().try_state::<ProfilesState>() {
                    if window
                        .app_handle()
                        .get_webview_window(window.label())
                        .is_none()
                    {
                        #[cfg(target_os = "macos")]
                        mac_window_state::forget(window.app_handle(), window.label());
                        state.forget_window(window.label());
                        crate::proxy_config::forget_window_webview_args(window.label());
                        #[cfg(target_os = "macos")]
                        mac_window_state::persist_live(window.app_handle());
                    }
                }
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label().starts_with("terminal-login-") {
                    let state = window.app_handle().state::<ProfilesState>();
                    let _lifecycle = state.lifecycle.lock().unwrap();
                    let mut pending = state.pending_account.lock().unwrap();
                    let mut pending_window = state.pending_account_window.lock().unwrap();
                    if pending_window.as_deref() == Some(window.label()) {
                        *pending = None;
                        *pending_window = None;
                    }
                    state.forget_window(window.label());
                    return;
                }
                // Also save here: exiting from this path (ExitApp) may not
                // deliver a Destroyed event before the process ends.
                save_terminal_size_from_window(window);
                let other_terminal_windows_live = window
                    .app_handle()
                    .webview_windows()
                    .into_iter()
                    .any(|(label, _)| label != window.label() && is_terminal_window(&label));
                let Some(close_behavior) =
                    window_close_behavior(window.label(), other_terminal_windows_live)
                else {
                    track_split_window(window.app_handle(), window.label(), false);
                    #[cfg(target_os = "macos")]
                    mac_window_state::mark_closing(window.app_handle(), window.label());
                    return;
                };
                match close_behavior {
                    MainWindowCloseBehavior::HideToTray => {
                        let _ = window.hide();
                        #[cfg(target_os = "macos")]
                        mac_window_state::mark_hidden(window.app_handle(), window.label());
                        api.prevent_close();
                    }
                    MainWindowCloseBehavior::ExitApp => {
                        api.prevent_close();
                        window.app_handle().exit(0);
                    }
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if matches!(&event, tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit) {
                // AppKit's native Quit can go straight to Exit. A tray/API
                // quit requests exit first, while every handle is still live.
                mac_window_state::save(app);
            }
            // Last chance to persist geometry: on some quit paths windows are
            // torn down without a Destroyed event reaching the handler above.
            if matches!(&event, tauri::RunEvent::Exit) {
                peer::shutdown_all(app);
                for (label, window) in app.webview_windows() {
                    if is_terminal_window(&label) {
                        save_terminal_size_from_webview(&window);
                    }
                }
            }
            // macOS: clicking the Dock icon re-opens the hidden window
            // (close-to-tray keeps the app running with no visible window).
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                if let Some(window) = focused_terminal_window(app) {
                    if !mac_window_state::is_restoring(app, window.label()) {
                        mac_window_state::mark_shown(app, window.label());
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = app;
                let _ = event;
            }
        });
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    fn pid(byte: u8) -> String {
        omtn_profiles::profile_id_from_bytes(&[byte; 16])
    }

    #[test]
    fn omta_entry_is_scoped_to_the_window_role() {
        for entry in ["terminal.html", "onboarding.html", "index.html", "trusted-devices.html"] {
            assert!(entry_allowed_for_window("main", entry), "{entry} in main");
            assert!(entry_allowed_for_window("terminal-7", entry), "{entry} in terminal");
        }
        assert!(!entry_allowed_for_window("main", "native-confirm.html"));
        assert!(!entry_allowed_for_window("terminal-7", "native-ssh-creds.html"));
        assert!(!entry_allowed_for_window("main", "profile-switcher.html"));
        assert!(entry_allowed_for_window("sensitive-confirm", "native-confirm.html"));
        assert!(!entry_allowed_for_window("sensitive-confirm", "terminal.html"));
        assert!(entry_allowed_for_window("ssh-creds", "native-ssh-creds.html"));
        assert!(entry_allowed_for_window("profile-switcher", "profile-switcher.html"));
        assert!(entry_allowed_for_window("profile-admin-picker", "profile-switcher.html"));
        assert!(!entry_allowed_for_window("profile-admin-picker", "admin.html"));
        assert!(entry_allowed_for_window("admin-default", "admin.html"));
        assert!(!entry_allowed_for_window("admin-default", "terminal.html"));
        assert!(!entry_allowed_for_window("oauth-p_x", "terminal.html"));
    }

    /// Issue #18 P0 regression guard: sensitive app events must ONLY be
    /// evaluated in the target WebView. `emit_to` injects the payload script
    /// into every WebView that registered the event name, even when the
    /// target filter yields no listener ids.
    #[test]
    fn native_events_use_target_eval_not_the_tauri_broadcaster() {
        let source = include_str!("main.rs");
        let start = source
            .find("pub(crate) fn emit_to_window(")
            .expect("emit_to_window");
        let end = source[start..]
            .find("/// True when the platform can actually partition")
            .expect("function end");
        let body = &source[start..start + end];
        assert!(!body.contains(".emit_to("), "broadcaster reintroduced: {body}");
        assert!(body.contains("window.eval(&script)"), "missing direct eval");

        let script = desktop_shell_init_script(None);
        assert!(script.contains("__omtDispatchNativeEvent"));
        assert!(script.contains("__omtListenEvent"));
        assert!(
            script.contains("__omtListenPatched"),
            "old-bundle listen bridge missing"
        );
    }

    #[test]
    fn multi_profile_capability_requires_the_exact_meta() {
        assert!(declares_omta_capability(
            r#"<head><meta name="omt-omta-caps" content="multi-profile-v1"><title>x</title></head>"#,
            "multi-profile-v1"
        ));
        assert!(declares_omta_capability(
            r#"<META content="a multi-profile-v1 b" name="omt-omta-caps">"#,
            "multi-profile-v1"
        ));
        assert!(!declares_omta_capability(
            r#"<meta name="omt-other" content="multi-profile-v1">"#,
            "multi-profile-v1"
        ));
        assert!(!declares_omta_capability(
            "<!-- multi-profile-v1 --><script>var x='multi-profile-v1'</script>",
            "multi-profile-v1"
        ));
    }

    #[test]
    fn profile_webview_store_identifiers_are_stable_and_distinct() {
        let a = profile_data_store_identifier("default");
        assert_eq!(a, profile_data_store_identifier("default"));
        assert_ne!(a, profile_data_store_identifier("p_00112233445566778899aabbccddeeff"));
        assert_ne!(
            profile_data_store_identifier("p_00112233445566778899aabbccddeeff"),
            profile_data_store_identifier("p_ffeeddccbbaa99887766554433221100")
        );
    }

    #[test]
    fn profile_config_paths_are_isolated_and_round_trip() {
        let home = tempfile::tempdir().unwrap();
        temp_env::with_var("HOME", Some(home.path().to_str().unwrap()), || {
            temp_env::with_var_unset("XDG_CONFIG_HOME", || {
                let other = pid(1);
                let legacy_path = config_path_for_profile(DEFAULT_PROFILE_ID).unwrap();
                let other_path = config_path_for_profile(&other).unwrap();
                assert_ne!(legacy_path, other_path);
                assert!(legacy_path.ends_with("oh-my-term/desktop.json"));
                assert!(other_path.ends_with(format!("profiles/{other}/desktop.json")));

                write_config_for_profile(
                    DEFAULT_PROFILE_ID,
                    &serde_json::json!({ "web_base_url": "https://legacy.example/" }),
                )
                .unwrap();
                write_config_for_profile(
                    &other,
                    &serde_json::json!({ "web_base_url": "https://other.example/" }),
                )
                .unwrap();

                assert_eq!(
                    read_config_for_profile(DEFAULT_PROFILE_ID)["web_base_url"],
                    "https://legacy.example/"
                );
                assert_eq!(
                    read_config_for_profile(&other)["web_base_url"],
                    "https://other.example/"
                );
            });
        });
    }

    /// Issue #18 review P1-4: a damaged legacy config must abort startup,
    /// not look like a virgin install that can re-bootstrap the old WebView
    /// (and its JWT) against a different server.
    #[test]
    fn damaged_legacy_config_is_not_treated_as_a_fresh_install() {
        let home = tempfile::tempdir().unwrap();
        temp_env::with_var("HOME", Some(home.path().to_str().unwrap()), || {
            temp_env::with_var_unset("XDG_CONFIG_HOME", || {
                let path = config_path().expect("config path");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                for broken in [
                    "{not json",
                    r#"{"web_base_url": 42}"#,
                    r#"{"web_base_url": "http://public.example/omt/"}"#,
                ] {
                    std::fs::write(&path, broken).unwrap();
                    let err = load_or_migrate_profile_registry()
                        .expect_err(&format!("must reject {broken}"));
                    assert!(
                        err.contains("legacy") || err.contains("unusable"),
                        "{broken}: {err}"
                    );
                    assert!(
                        !profiles_store_path().unwrap().exists(),
                        "a rejected legacy config must not write a fresh registry"
                    );
                }
            });
        });
    }

    /// Issue #18 review P1-4: desktop URL policy is re-checked on every
    /// registry load, so a hand-edited `profiles.json` cannot smuggle plain
    /// http or an unnormalized base past the create/onboarding gate.
    #[test]
    fn desktop_registry_revalidates_url_policy_and_the_default_profile() {
        let reg = omtn_profiles::parse_registry(
            r#"{"schema":1,"profiles":[
                {"id":"default","name":"D","web_base_url":"http://public.example/omt/","storage_mode":"default_legacy","profile_rev":1,"lifecycle_state":"active","created_at":1}
            ],"last_active_profile_id":"default","bootstrap_completed":true}"#,
        )
        .expect("shared core accepts http");
        assert!(validate_desktop_registry(&reg).is_err(), "plain http must fail");

        let reg = omtn_profiles::parse_registry(
            r#"{"schema":1,"profiles":[
                {"id":"default","name":"D","web_base_url":"https://example.com/omt","storage_mode":"default_legacy","profile_rev":1,"lifecycle_state":"active","created_at":1}
            ],"last_active_profile_id":"default","bootstrap_completed":true}"#,
        )
        .expect("shared core accepts an unnormalized path");
        assert!(validate_desktop_registry(&reg).is_err(), "missing trailing slash must fail");

        let reg = omtn_profiles::parse_registry(
            r#"{"schema":1,"profiles":[
                {"id":"p_11111111111111111111111111111111","name":"P","web_base_url":"https://example.com/omt/","storage_mode":"webview_partition","profile_rev":1,"lifecycle_state":"active","created_at":1}
            ],"last_active_profile_id":"p_11111111111111111111111111111111","bootstrap_completed":true}"#,
        )
        .expect("shared core shape");
        assert!(
            validate_desktop_registry(&reg).is_ok(),
            "surviving partitioned profiles remain valid after deleting the legacy default"
        );
    }

    #[test]
    fn window_bindings_are_profile_scoped_and_instance_ids_never_reuse() {
        let state = ProfilesState::new(ProfileRegistry::default());
        let a = pid(1);
        let b = pid(2);
        let first = state.bind_window("terminal-2", &a, WindowRole::Terminal);
        assert_eq!(
            state.binding("terminal-2").unwrap().profile_id,
            a,
            "a bound window resolves its own profile"
        );
        state.forget_window("terminal-2");
        assert!(state.binding("terminal-2").is_none());
        let second = state.bind_window("terminal-2", &b, WindowRole::Terminal);
        assert_ne!(
            first, second,
            "a reused window label must never resurrect its old instance id"
        );
        assert_eq!(state.binding("terminal-2").unwrap().profile_id, b);
    }

    #[test]
    fn identity_window_profile_id_allows_fresh_default_terminal_only() {
        let empty = ProfileRegistry::default();
        let default_term = WindowBinding {
            profile_id: DEFAULT_PROFILE_ID.to_string(),
            role: WindowRole::Terminal,
            instance_id: 1,
        };
        let default_admin = WindowBinding {
            profile_id: DEFAULT_PROFILE_ID.to_string(),
            role: WindowRole::Admin,
            instance_id: 2,
        };
        assert_eq!(
            resolve_identity_window_profile_id("main", Some(&default_term), &empty, None).unwrap(),
            DEFAULT_PROFILE_ID,
            "fresh install main terminal window must resolve default identity before first profile"
        );
        assert!(
            resolve_identity_window_profile_id("admin", Some(&default_admin), &empty, None).is_err(),
            "non-terminal window must remain fail-closed even on empty registry"
        );
        assert!(
            resolve_identity_window_profile_id("profile-switcher", None, &empty, None).is_err(),
            "unbound window must remain fail-closed even on empty registry"
        );

        let non_empty = omtn_profiles::parse_registry(
            r#"{"schema":1,"profiles":[
                {"id":"p_11111111111111111111111111111111","name":"P","web_base_url":"https://example.com/omt/","storage_mode":"webview_partition","profile_rev":1,"lifecycle_state":"active","created_at":1}
            ],"last_active_profile_id":"p_11111111111111111111111111111111","bootstrap_completed":true}"#,
        )
        .unwrap();
        assert!(
            resolve_identity_window_profile_id("main", Some(&default_term), &non_empty, None).is_err(),
            "stale default binding must fail closed once registry is non-empty"
        );
        let active = &non_empty.profiles[0];
        assert_eq!(
            resolve_identity_window_profile_id("terminal-2", Some(&default_term), &non_empty, Some(active)).unwrap(),
            active.id,
            "active window profile always wins"
        );
    }

    #[test]
    fn first_run_migration_creates_the_legacy_default_profile() {
        let home = tempfile::tempdir().unwrap();
        temp_env::with_var("HOME", Some(home.path().to_str().unwrap()), || {
            temp_env::with_var_unset("XDG_CONFIG_HOME", || {
                write_config(
                    &serde_json::json!({ "web_base_url": "https://legacy.example/omt/" }),
                )
                .unwrap();
                let registry = load_or_migrate_profile_registry().expect("migrates");
                assert!(registry.bootstrap_completed);
                assert_eq!(registry.profiles.len(), 1);
                assert_eq!(registry.profiles[0].id, DEFAULT_PROFILE_ID);
                assert_eq!(registry.profiles[0].storage_mode, StorageMode::DefaultLegacy);
                assert_eq!(
                    registry.profiles[0].web_base_url,
                    "https://legacy.example/omt/"
                );

                // A second load reads the persisted registry; a damaged file
                // is a hard error, never a silent fresh install.
                let reloaded = load_or_migrate_profile_registry().expect("reloads");
                assert_eq!(reloaded, registry);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(profiles_store_path().unwrap())
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777;
                    assert_eq!(mode, 0o600, "profiles.json must be 0600");
                }
                std::fs::write(profiles_store_path().unwrap(), b"{ not json").unwrap();
                assert!(load_or_migrate_profile_registry().is_err());
            });
        });
    }

    #[test]
    fn titles_disambiguate_only_when_two_profiles_exist() {
        let single = omtn_profiles::migrate_legacy(
            Some("https://a.example/"),
            false,
            1,
        )
        .unwrap();
        let default = find_profile(&single, DEFAULT_PROFILE_ID).unwrap();
        assert_eq!(profile_window_title(&single, Some(default), false), "Oh My Term");

        let mut multi = single.clone();
        omtn_profiles::add_profile(
            &mut multi,
            pid(3),
            "Staging",
            "https://staging.example:8443/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        let default = find_profile(&multi, DEFAULT_PROFILE_ID).unwrap();
        let staging = find_profile(&multi, &pid(3)).unwrap();
        assert_eq!(
            profile_window_title(&multi, Some(default), false),
            "omt [a] - Default"
        );
        assert_eq!(
            profile_window_title(&multi, Some(staging), false),
            "omt [staging] - Staging"
        );
        assert_eq!(
            profile_window_title(&multi, Some(staging), true),
            "omt [staging] - Staging (Admin)"
        );
        // IP hosts are not truncated at the first dot.
        let mut ip_reg = multi.clone();
        ip_reg.profiles[0].web_base_url = "https://10.20.30.40:8443/".to_string();
        let ip_profile = find_profile(&ip_reg, DEFAULT_PROFILE_ID).unwrap();
        assert_eq!(
            profile_window_title(&ip_reg, Some(ip_profile), false),
            "omt [10.20.30.40] - Default"
        );
    }

    /// Remembered window geometry: sane values round-trip, invalid or
    /// below-minimum values never resize the window into a bad state.
    #[test]
    fn saved_terminal_size_is_clamped_and_tolerates_damage() {
        assert_eq!(
            parse_terminal_size(r#"{"schema":1,"terminal":{"width":1400,"height":900}}"#),
            Some((1400.0, 900.0))
        );
        // Below the window's minimum: clamp up instead of shrinking it.
        assert_eq!(
            parse_terminal_size(r#"{"terminal":{"width":300,"height":200}}"#),
            Some((800.0, 600.0))
        );
        assert_eq!(parse_terminal_size("not json"), None);
        assert_eq!(parse_terminal_size(r#"{"terminal":{"width":"1400"}}"#), None);
        assert_eq!(clamp_terminal_size(f64::NAN, 900.0), None);
        assert_eq!(clamp_terminal_size(f64::INFINITY, 900.0), None);
    }

    /// The switcher's reachability probe must append the version path to the
    /// mount base (trailing slash normalized) and never downgrade to http.
    #[test]
    fn probe_url_keeps_the_mount_and_requires_https() {
        assert_eq!(
            probe_version_url("https://sg.example/omt/").unwrap().as_str(),
            "https://sg.example/omt/api/v1/version"
        );
        assert_eq!(
            probe_version_url("https://sg.example").unwrap().as_str(),
            "https://sg.example/api/v1/version"
        );
        assert!(probe_version_url("http://sg.example/").is_err());
    }

    /// The terminal page syncs `document.title` (the active session label)
    /// through `shell_set_window_title`; that sync used to REPLACE the native
    /// title, so the profile name disappeared as soon as a session named
    /// itself. The composed title must keep the prefix and append the label.
    #[test]
    fn renderer_titles_keep_the_profile_prefix() {
        let single =
            omtn_profiles::migrate_legacy(Some("https://a.example/"), false, 1).unwrap();
        let default = find_profile(&single, DEFAULT_PROFILE_ID).unwrap();
        // Single profile keeps the historical behaviour: the label is the title.
        assert_eq!(
            compose_window_title(&single, Some(default), false, "deploy"),
            "deploy"
        );
        assert_eq!(
            compose_window_title(&single, Some(default), false, "Oh My Term - Terminal"),
            "Oh My Term"
        );

        let mut multi = single.clone();
        omtn_profiles::add_profile(
            &mut multi,
            pid(3),
            "Staging",
            "https://staging.example:8443/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        let default = find_profile(&multi, DEFAULT_PROFILE_ID).unwrap();
        assert_eq!(
            compose_window_title(&multi, Some(default), false, "deploy"),
            "deploy [a] - Default"
        );
        // Generic page titles add nothing; the app short name stands in for
        // the session label.
        assert_eq!(
            compose_window_title(&multi, Some(default), false, "Oh My Term - Terminal"),
            "omt [a] - Default"
        );
        assert_eq!(
            compose_window_title(&multi, Some(default), false, ""),
            "omt [a] - Default"
        );
        let staging = find_profile(&multi, &pid(3)).unwrap();
        assert_eq!(
            compose_window_title(&multi, Some(staging), true, "Oh My Term - Admin"),
            "omt [staging] - Staging (Admin)"
        );
        assert_eq!(
            compose_window_title(&multi, Some(staging), true, "deploy"),
            "deploy [staging] - Staging (Admin)"
        );
    }

    #[test]
    fn profile_delete_tombstone_hides_profile_then_purges_it() {
        let mut reg = omtn_profiles::migrate_legacy(Some("https://a.example/"), false, 1).unwrap();
        let id = pid(4);
        omtn_profiles::add_profile(
            &mut reg,
            id.clone(),
            "Temp",
            "https://temp.example/",
            StorageMode::WebviewPartition,
            2,
        )
        .unwrap();
        assert!(find_profile(&reg, &id).is_some());
        omtn_profiles::mark_deleting(&mut reg, &id).unwrap();
        assert!(find_profile(&reg, &id).is_none(), "tombstone is hidden");
        assert_eq!(omtn_profiles::pending_deletions(&reg), vec![id.clone()]);
        assert_eq!(
            reg.last_active_profile_id.as_deref(),
            Some(DEFAULT_PROFILE_ID),
            "last-active falls back to another active profile"
        );
        omtn_profiles::finish_delete(&mut reg, &id).unwrap();
        assert!(reg.profiles.iter().all(|p| p.id != id));
    }

    fn direct_confirm_device(
        address: &str,
        fingerprint: &str,
        tailscale: Option<omt_common::models::TailscaleEndpoint>,
    ) -> omtn_profiles::DirectDevice {
        omtn_profiles::DirectDevice {
            address: address.parse().unwrap(),
            fingerprint: fingerprint.to_string(),
            tailscale,
        }
    }

    fn direct_confirm_derp(url: &str, ip_derp: bool, cert_sha256: Option<&str>) -> omt_common::models::DerpServerSpec {
        omt_common::models::DerpServerSpec {
            url: url.to_string(),
            name: None,
            ip_derp,
            cert_sha256: cert_sha256.map(str::to_string),
            sni: None,
            host_header: None,
            cert_name: None,
            ipv4: None,
            ipv6: None,
            stun_port: None,
        }
    }

    #[test]
    fn direct_device_confirm_summary_shows_relay_security_and_handles_derp_only() {
        let node_key = format!("nodekey:{}", "ab".repeat(32));
        let derp_only = direct_confirm_device(
            "0.0.0.0:0",
            "",
            Some(omt_common::models::TailscaleEndpoint {
                node_key: node_key.clone(),
                derp_servers: vec![
                    direct_confirm_derp("https://derp.example", false, None),
                    direct_confirm_derp("http://relay.example:8080", true, None),
                    direct_confirm_derp(
                        "https://192.0.2.10",
                        true,
                        Some("sha256-raw:0000000000000000000000000000000000000000000000000000000000000000"),
                    ),
                    direct_confirm_derp("https://selfsigned.example", true, None),
                ],
                tailscale_ip: Some("100.64.0.7".to_string()),
            }),
        );
        let summary = direct_device_confirm_summary(&derp_only);
        assert!(!summary.contains("0.0.0.0:0"), "{summary}");
        assert!(summary.contains(&node_key), "{summary}");
        assert!(summary.contains("Tailscale IP: 100.64.0.7"), "{summary}");
        assert!(summary.contains("https://derp.example (HTTPS CA)"), "{summary}");
        assert!(summary.contains("http://relay.example:8080 (plaintext HTTP)"), "{summary}");
        assert!(summary.contains("https://192.0.2.10 (IP-DERP cert-pinned)"), "{summary}");
        assert!(summary.contains("https://selfsigned.example (IP-DERP unverified TLS)"), "{summary}");

        let direct = direct_confirm_device("127.0.0.1:4222", "", None);
        let summary = direct_device_confirm_summary(&direct);
        assert_eq!(summary, "127.0.0.1:4222");

        let fields = direct_device_update_fields("Laptop", &direct, &derp_only);
        let labels: Vec<&str> = fields.iter().map(|field| field.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "nc_profile_name",
                "nc_server_current",
                "nc_server_new",
                "nc_peer_fingerprint_remote",
            ]
        );
        assert_eq!(fields[0].value, "Laptop");
        assert_eq!(fields[1].value, "127.0.0.1:4222");
        assert!(fields[2].value.contains("IP-DERP cert-pinned"));
        assert_eq!(fields[3].value, "nc_direct_tofu_value");
        assert!(fields[3].value_is_key);
    }
}
