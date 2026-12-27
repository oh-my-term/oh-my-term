//! omt agent native command family for omtn-android / omtn-ios
//! (agent-harness contract §5.1 secrets + http_fetch, §5.2 fs; §5.3 mcp is
//! desktop-only). Shared logic lives in `crates/omtn_agent.rs` (included
//! via `#[path]` from lib.rs); this file owns the mobile-side pieces:
//!
//! * the secret store — one EncryptedSharedPreferences blob under the
//!   native-only key `agent_secrets` (NOT on the JS storage-bridge
//!   whitelist, so the renderer cannot read or write it via
//!   storage_get/storage_set; same pattern as OMTA_UPDATE_CONFIG_KEY);
//! * the fs grant store — same treatment under `agent_fs_grants`. Mobile
//!   has exactly ONE grant, auto-provisioned: the app-private
//!   `<app-data>/agent-workspace` directory, read_write, no confirm needed
//!   (an app-private directory has no privilege boundary to cross — §5.2's
//!   android exception). Custom-path `agent_fs_grant_add` and grant removal
//!   return symmetric "not supported" errors: the mobile grant table is
//!   built-in, not user-managed;
//! * the sensitive-confirm wiring (kind `agent-secret-store`): the confirm
//!   view shows the secret NAME and its allowed_origins — the origins ARE
//!   the security boundary, the value is never displayed. Android is
//!   single-window, so confirming navigates the main window to the confirm
//!   page, destroying the invoking page: the set/remove commands return a
//!   "confirmation required" error, and `native_confirm_resolve` arms a
//!   single-use TTL approval slot bound to the exact approved payload —
//!   the re-invoked command completes against it (export-identity and
//!   identity-intent-sign template);
//! * `agent_http_fetch` / `agent_http_cancel` — validation + in-flight guard,
//!   then the shared driver emits `agent-http:<id>:chunk|done|error`. P1a
//!   policy: every fetch must spend a stored secret, so the origin pin always
//!   applies.
//! * `agent_mcp_*` — symmetric "not supported" stubs on BOTH device and
//!   host builds (§5.0: no MCP process surface on mobile; the mcp section
//!   of omtn_agent.rs does not even compile here — feature `agent-mcp` is
//!   omtn-desktop only).
//!
//! Commands compile identically on host builds (unit tests); only the two
//! storage backend hooks below differ — on host they report "only
//! available on device", which keeps every shared mechanism exercised.

use std::sync::{Arc, Mutex, OnceLock};

use crate::omtn_agent::{self, HttpFetchReq, ValidatedFetch};

/// Sensitive-confirm kind for storing/destroying an agent credential.
pub const SECRET_CONFIRM_KIND: &str = "agent-secret-store";

/// Native storage key for the whole agent secret store. Deliberately not a
/// bridge-allowed key: `validate_storage_bridge_key` only admits
/// `web_base_url`, so no renderer can reach the blob.
const AGENT_SECRETS_KEY: &str = "agent_secrets";

/// Native storage key for the fs grant store (same protection).
const AGENT_FS_GRANTS_KEY: &str = "agent_fs_grants";

/// Managed state for the agent command family.
#[derive(Default)]
pub struct AgentState {
    /// In-flight `agent_http_fetch` request ids and their cancellation
    /// channels. The native webview label is stored with each id so a future
    /// multi-window host cannot cancel another window's request.
    pub http: Arc<omtn_agent::HttpRequestTable>,
}

// ---------- store backend hooks ----------
// The only cfg split for storage: device = EncryptedSharedPreferences via
// the storage JNI bridge; host = a loud "not available" error.

#[cfg(any(target_os = "android", target_os = "ios"))]
fn load_store_bytes(key: &str) -> Result<Option<Vec<u8>>, String> {
    crate::storage::get_secret(key).map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn load_store_bytes(key: &str) -> Result<Option<Vec<u8>>, String> {
    Err(format!("agent store ({key}) is only available on device"))
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn save_store_bytes(key: &str, bytes: &[u8]) -> Result<(), String> {
    crate::storage::set_secret(key, bytes).map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn save_store_bytes(key: &str, _bytes: &[u8]) -> Result<(), String> {
    Err(format!("agent store ({key}) is only available on device"))
}

// ---------- secret store access (common) ----------

/// Serializes read-modify-write cycles on the store blobs.
fn store_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

// Async + spawn_blocking: storage I/O must stay off the main thread (JNI
// bridge + keystore commits are blocking; see the storage module docs).

async fn read_store() -> Result<omtn_agent::SecretStore, String> {
    tokio::task::spawn_blocking(|| match load_store_bytes(AGENT_SECRETS_KEY)? {
        Some(bytes) => omtn_agent::SecretStore::from_json_bytes(&bytes),
        None => Ok(omtn_agent::SecretStore::default()),
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn mutate_store<R, F>(f: F) -> Result<R, String>
where
    F: FnOnce(&mut omtn_agent::SecretStore) -> Result<R, String> + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _guard = store_lock().lock().unwrap();
        let mut store = match load_store_bytes(AGENT_SECRETS_KEY)? {
            Some(bytes) => omtn_agent::SecretStore::from_json_bytes(&bytes)?,
            None => omtn_agent::SecretStore::default(),
        };
        let out = f(&mut store)?;
        let bytes = store.to_json_bytes()?;
        save_store_bytes(AGENT_SECRETS_KEY, &bytes)?;
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- §5.2 fs grant store + the built-in workspace grant ----------

async fn mutate_grants<R, F>(f: F) -> Result<R, String>
where
    F: FnOnce(&mut omtn_agent::FsGrantStore) -> Result<R, String> + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _guard = store_lock().lock().unwrap();
        let mut store = match load_store_bytes(AGENT_FS_GRANTS_KEY)? {
            Some(bytes) => omtn_agent::FsGrantStore::from_json_bytes(&bytes)?,
            None => omtn_agent::FsGrantStore::default(),
        };
        let out = f(&mut store)?;
        let bytes = store.to_json_bytes()?;
        save_store_bytes(AGENT_FS_GRANTS_KEY, &bytes)?;
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// App-private data directory. Device: the real path resolver; host: the
/// loud device-only gap (the load/save hook pattern — keeps every consumer
/// of the workspace grant compiled and exercised on host builds).
#[cfg(any(target_os = "android", target_os = "ios"))]
fn app_data_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri::Manager;
    app.path().app_data_dir().map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn app_data_dir(_app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    Err("agent fs workspace is only available on device".to_string())
}

/// The auto-provisioned app-private workspace: `<app-data>/agent-workspace`,
/// read_write, NO confirmation (§5.2 android exception — an app-private
/// directory has no privilege boundary to cross).
async fn workspace_grant(app: &tauri::AppHandle) -> Result<omtn_agent::FsGrant, String> {
    let data_dir = app_data_dir(app)?;
    let (grant, root_id) = tokio::task::spawn_blocking(move || {
        let workspace = data_dir.join("agent-workspace");
        std::fs::create_dir_all(&workspace)
            .map_err(|e| format!("create agent workspace failed: {e}"))?;
        let validated =
            omtn_agent::validate_fs_grant_add(&workspace.to_string_lossy(), "read_write")?;
        let grant = omtn_agent::FsGrant {
            path: validated.path.clone(),
            mode: validated.mode,
        };
        Ok::<_, String>((grant, validated.root_id))
    })
    .await
    .map_err(|e| e.to_string())??;
    // Upsert on every use: the grant is derived state, the store is the
    // cache. A fresh install (or wiped store) re-provisions transparently.
    mutate_grants(move |store| {
        store.set(&root_id, grant.clone());
        Ok(grant)
    })
    .await
}

/// Resolve the grant a root_id refers to. Mobile only ever has the built-in
/// workspace grant — provisioning it first keeps a fresh install working
/// with zero ceremony, and any other root_id is simply unknown.
pub(crate) async fn grant_for_root(
    app: &tauri::AppHandle,
    root_id: &str,
) -> Result<omtn_agent::FsGrant, String> {
    if !omtn_agent::valid_fs_root_id(root_id) {
        return Err(format!("invalid agent fs root id: {root_id:?}"));
    }
    workspace_grant(app).await?;
    read_grants()
        .await?
        .get(root_id)
        .cloned()
        .ok_or_else(|| format!("no such agent fs grant: {root_id}"))
}

async fn read_grants() -> Result<omtn_agent::FsGrantStore, String> {
    tokio::task::spawn_blocking(|| match load_store_bytes(AGENT_FS_GRANTS_KEY)? {
        Some(bytes) => omtn_agent::FsGrantStore::from_json_bytes(&bytes),
        None => Ok(omtn_agent::FsGrantStore::default()),
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn apply_secret_set(record: &omtn_agent::ValidatedSecretSet) -> Result<(), String> {
    let name = record.name.clone();
    let secret = omtn_agent::AgentSecret {
        value: record.value.clone(),
        allowed_origins: record.allowed_origins.clone(),
    };
    mutate_store(move |store| {
        store.set(&name, secret);
        Ok(())
    })
    .await
}

async fn apply_secret_remove(name: &str) -> Result<(), String> {
    let name = name.to_string();
    mutate_store(move |store| {
        store
            .remove(&name)
            .map(|_| ())
            .ok_or_else(|| format!("no such agent secret: {name}"))
    })
    .await
}

// ---------- single-use approval slot (confirm → re-invoke) ----------

/// How long an approved secret change lets the re-invoked command apply.
/// Single-use and short: one approval = one change (export-identity bar).
pub(crate) const AGENT_SECRET_APPROVAL_TTL_SECS: u64 = 120;

/// sha256 over the exact change the user approved (action + name + value +
/// origins). The re-invoked command only consumes the slot when its own
/// arguments hash to the same value — a compromised page cannot spend the
/// approval on different content than what the confirm view showed.
pub(crate) fn agent_secret_change_digest(
    action: &str,
    name: &str,
    value: Option<&str>,
    allowed_origins: &[String],
) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(
        format!(
            "{action}\u{0}{name}\u{0}{}\u{0}{}",
            value.unwrap_or(""),
            allowed_origins.join("\u{1}")
        )
        .as_bytes(),
    )
    .into()
}

/// (granted-at, digest of the approved change).
type AgentSecretApproval = (std::time::Instant, [u8; 32]);

/// Slot, not queue: a newer approval replaces an unconsumed older one — no
/// growth.
fn agent_secret_approval_store() -> &'static Mutex<Option<AgentSecretApproval>> {
    static STORE: OnceLock<Mutex<Option<AgentSecretApproval>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(None))
}

/// Armed by `native_confirm_resolve` after the user approves (device only —
/// resolve itself is cfg(android, ios); tests arm it directly).
#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) fn grant_agent_secret_approval(payload_sha256: [u8; 32]) {
    *agent_secret_approval_store().lock().unwrap() =
        Some((std::time::Instant::now(), payload_sha256));
}

/// Consume a live approval for EXACTLY this change. Burns a stale or
/// mismatched slot without granting (mismatch = ask again).
fn take_fresh_agent_secret_approval(payload_sha256: &[u8; 32]) -> bool {
    let mut slot = agent_secret_approval_store().lock().unwrap();
    let fresh = slot.is_some_and(|(at, expected)| {
        at.elapsed() < std::time::Duration::from_secs(AGENT_SECRET_APPROVAL_TTL_SECS)
            && expected == *payload_sha256
    });
    *slot = None;
    fresh
}

// ---------- confirm gates ----------
// Device: prepare the sensitive-confirm and navigate the main window to it
// (destroying the invoking page — hence the confirmation-required error
// the commands return afterwards). Host builds never get here (read_store
// has already failed with the device-only error); the stub stays
// fail-closed in case a future path reaches it.

/// Ok(true) = confirmation opened (resolve arms the approval slot);
/// Ok(false) = unchanged change, apply directly.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn gate_secret_set(
    app: &tauri::AppHandle,
    existing_desc: Option<String>,
    existing_present: bool,
    record: &omtn_agent::ValidatedSecretSet,
) -> Result<bool, String> {
    // Native system dialog instead of the confirm-page navigation (mobile
    // real-device feedback): the navigation destroyed the invoking page
    // (config lost), tripped the leave-page warning, and needed a second
    // save to apply. A system AlertDialog keeps the #178 gesture property —
    // page JS cannot click it — without leaving the page. Ok(false) applies
    // the change directly; a declined dialog is an error.
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let message = if zh {
        format!(
            "为 agent 存储这个 API 密钥？页面永远无法读回它，且只会发送到：{}",
            record.allowed_origins.join(", ")
        )
    } else {
        format!(
            "Store this API key for the agent? It can never be read back by the page and will only be sent to: {}",
            record.allowed_origins.join(", ")
        )
    };
    let title = match (zh, existing_present) {
        (true, true) => "替换 agent API 密钥",
        (true, false) => "存储 agent API 密钥",
        (false, true) => "Replace agent API key",
        (false, false) => "Store agent API key",
    };
    let (ok_label, cancel_label) = if zh {
        ("存储", "取消")
    } else {
        ("Store", "Cancel")
    };
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    app.dialog()
        .message(message)
        .title(title)
        .buttons(MessageDialogButtons::OkCancelCustom(
            ok_label.to_string(),
            cancel_label.to_string(),
        ))
        .show(move |answer| {
            let _ = tx.send(answer);
        });
    let approved = rx
        .await
        .map_err(|_| "confirmation dialog closed without an answer".to_string())?;
    if !approved {
        return Err("agent secret change declined".to_string());
    }
    Ok(false)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
async fn gate_secret_remove(app: &tauri::AppHandle, name: &str) -> Result<bool, String> {
    // Destruction class: still confirmed, via the same system dialog.
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let (message, title, ok_label, cancel_label) = if zh {
        (
            format!("移除已存储的 agent 密钥“{name}”？"),
            "移除 agent API 密钥",
            "移除",
            "取消",
        )
    } else {
        (
            format!("Remove the stored agent key \"{name}\"?"),
            "Remove agent API key",
            "Remove",
            "Cancel",
        )
    };
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    app.dialog()
        .message(message)
        .title(title)
        .buttons(MessageDialogButtons::OkCancelCustom(
            ok_label.to_string(),
            cancel_label.to_string(),
        ))
        .show(move |answer| {
            let _ = tx.send(answer);
        });
    let approved = rx
        .await
        .map_err(|_| "confirmation dialog closed without an answer".to_string())?;
    if !approved {
        return Err("agent secret change declined".to_string());
    }
    Ok(false)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn gate_secret_set(
    _app: &tauri::AppHandle,
    _existing_desc: Option<String>,
    _existing_present: bool,
    _record: &omtn_agent::ValidatedSecretSet,
) -> Result<bool, String> {
    Err("agent secrets are only available on device".to_string())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn gate_secret_remove(_app: &tauri::AppHandle, _name: &str) -> Result<bool, String> {
    Err("agent secrets are only available on device".to_string())
}

// ---------- commands ----------
// rename_all = "snake_case" throughout: the omta agent bridge
// (web/src/js/agent/provider.js) invokes with snake_case keys
// (request_id/secret_name/...), matching the contract signatures — not
// tauri's camelCase default.

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_secret_set(
    app: tauri::AppHandle,
    name: String,
    value: String,
    allowed_origins: Vec<String>,
) -> Result<(), String> {
    let record = omtn_agent::validate_secret_set(&name, &value, &allowed_origins)?;
    let digest = agent_secret_change_digest(
        "set",
        &record.name,
        Some(&record.value),
        &record.allowed_origins,
    );
    if take_fresh_agent_secret_approval(&digest) {
        return apply_secret_set(&record).await;
    }
    let existing = read_store().await?;
    let existing_desc = existing
        .get(&record.name)
        .map(|s| omtn_agent::secret_descriptor(&s.value, &s.allowed_origins));
    if gate_secret_set(
        &app,
        existing_desc,
        existing.get(&record.name).is_some(),
        &record,
    )
    .await?
    {
        // The confirm page replaced the invoking context; resolve arms the
        // approval slot and the re-invoked set completes.
        return Err(
            "confirmation required — approve the secret change in the confirmation screen"
                .to_string(),
        );
    }
    // Unchanged re-set (or approval-consumed path above): apply directly.
    apply_secret_set(&record).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_secret_remove(app: tauri::AppHandle, name: String) -> Result<(), String> {
    if !omtn_agent::valid_secret_name(&name) {
        return Err(format!("invalid agent secret name: {name:?}"));
    }
    let digest = agent_secret_change_digest("remove", &name, None, &[]);
    if take_fresh_agent_secret_approval(&digest) {
        return apply_secret_remove(&name).await;
    }
    if read_store().await?.get(&name).is_none() {
        return Err(format!("no such agent secret: {name}"));
    }
    if gate_secret_remove(&app, &name).await? {
        return Err(
            "confirmation required — approve the secret change in the confirmation screen"
                .to_string(),
        );
    }
    apply_secret_remove(&name).await
}

/// Names only — there is deliberately no command that returns a value.
#[tauri::command]
pub async fn agent_secret_list() -> Result<Vec<String>, String> {
    Ok(read_store().await?.names())
}

/// Origin-bound presence check (`"allowed"` | `"origin_mismatch"` | `"absent"`).
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_secret_status(name: String, origin: String) -> Result<String, String> {
    Ok(read_store()
        .await?
        .origin_status(&name, &origin)?
        .to_string())
}

/// Resolve the fetch against the secret store. Default calls require a stored
/// secret (origin-pinned); explicit `public_fetch` calls with no secret allow
/// Osan's user-approved `http_fetch` tool without attaching any stored secret.
async fn validated_fetch_with_secret_or_public(
    req: HttpFetchReq,
    public_fetch: bool,
) -> Result<ValidatedFetch, String> {
    if public_fetch && req.secret_name.is_none() && req.secret_scheme.is_none() {
        return omtn_agent::validate_fetch(req, None);
    }
    validated_fetch_with_secret(req).await
}

async fn validated_fetch_with_secret(req: HttpFetchReq) -> Result<ValidatedFetch, String> {
    let secret_name = req.secret_name.clone().ok_or_else(|| {
        "agent_http_fetch requires secret_name — store a secret and pin its allowed_origins first"
            .to_string()
    })?;
    let scheme = req.secret_scheme.clone().ok_or_else(|| {
        "agent_http_fetch requires secret_scheme when secret_name is set".to_string()
    })?;
    let store = read_store().await?;
    let secret = store
        .get(&secret_name)
        .ok_or_else(|| format!("no such agent secret: {secret_name}"))?
        .clone();
    omtn_agent::validate_fetch(req, Some((&secret, &scheme)))
}

/// Fire-and-forget like `ws_proxy_open`: validation failures reject the
/// invoke; from there the shared driver owns the request and emits
/// `agent-http:<request_id>:chunk|done|error` with exactly one terminal.
/// Args are top-level snake_case keys — the omta bridge invokes exactly the
/// contract shape (web/src/js/agent/provider.js), so the parameter list is
/// the fixed wire signature (same allow as the rename-intent commands).
#[allow(clippy::too_many_arguments)]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_http_fetch(
    app: tauri::AppHandle,
    state: tauri::State<'_, AgentState>,
    window: tauri::WebviewWindow,
    request_id: String,
    url: String,
    method: String,
    headers: std::collections::HashMap<String, String>,
    body_b64: Option<String>,
    secret_name: Option<String>,
    secret_scheme: Option<String>,
    headers_only: Option<bool>,
    public_fetch: Option<bool>,
) -> Result<(), String> {
    let owner = window.label().to_string();
    let cancel = state.http.reserve_scoped("", &request_id, &owner)?;
    let req = HttpFetchReq {
        request_id: request_id.clone(),
        url,
        method,
        headers,
        body_b64,
        secret_name,
        secret_scheme,
        headers_only: headers_only.unwrap_or(false),
    };
    let spec = match validated_fetch_with_secret_or_public(req, public_fetch.unwrap_or(false)).await {
        Ok(spec) => spec,
        Err(error) => {
            state.http.release_scoped("", &request_id, &owner);
            return Err(error);
        }
    };
    let app_bg = app.clone();
    let rid = spec.request_id.clone();
    let http = state.http.clone();
    tokio::spawn(async move {
        omtn_agent::drive_http_fetch_with_cancel(
            &app_bg,
            spec,
            cancel,
            crate::proxy_config::egress_for_updater(), // #3 §4: the fetch follows the shell's egress decision
        )
        .await;
        http.release_scoped("", &rid, &owner);
    });
    Ok(())
}

/// Cancel an in-flight HTTP request belonging to the invoking webview.
/// Completion races are deliberately idempotent: a request that already
/// emitted its terminal event is treated as successfully cancelled from the
/// renderer's cleanup perspective, while a different window is rejected.
#[tauri::command(rename_all = "snake_case")]
pub fn agent_http_cancel(
    state: tauri::State<'_, AgentState>,
    window: tauri::WebviewWindow,
    request_id: String,
) -> Result<(), String> {
    let owner = window.label().to_string();
    match state.http.cancel_scoped("", &request_id, &owner) {
        omtn_agent::HttpCancelResult::Cancelled
        | omtn_agent::HttpCancelResult::AlreadyCancelled
        | omtn_agent::HttpCancelResult::NotFound => Ok(()),
        omtn_agent::HttpCancelResult::WrongOwner => {
            Err("agent HTTP request belongs to another webview".to_string())
        }
        omtn_agent::HttpCancelResult::InvalidRequestId => {
            Err(format!("invalid agent HTTP request id: {request_id:?}"))
        }
    }
}

// ---------- §5.2 agent_fs_* ----------
//
// Mobile grant model (§5.2 android exception): exactly one grant, the
// app-private workspace, auto-provisioned read_write with NO confirmation
// (an app-private directory has no privilege boundary to cross — other
// apps and host paths are unreachable). Custom paths and grant removal are
// not part of the mobile surface, so those commands return symmetric
// "not supported" errors on device AND host builds (§5.0 stub pattern).

/// Custom-path grants are a desktop concept: on mobile the ONLY grant is
/// the built-in app-private workspace (no confirm needed, nothing for the
/// user to choose).
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_grant_add(
    _path: String,
    _mode: String,
) -> Result<omtn_agent::FsGrantInfo, String> {
    Err(
        "custom agent fs grants are not supported on mobile — the app workspace grant is built in"
            .to_string(),
    )
}

/// The built-in grant cannot be removed either: the table is derived state,
/// not a user-managed list.
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_grant_remove(_root_id: String) -> Result<(), String> {
    Err("removing the built-in agent fs workspace grant is not supported on mobile".to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_grant_list(
    app: tauri::AppHandle,
) -> Result<Vec<omtn_agent::FsGrantInfo>, String> {
    // Provision-on-list keeps a fresh install usable with zero ceremony.
    workspace_grant(&app).await?;
    Ok(read_grants().await?.infos())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_read(
    app: tauri::AppHandle,
    root_id: String,
    rel_path: String,
    max_bytes: Option<u64>,
) -> Result<omtn_agent::FsReadOut, String> {
    let grant = grant_for_root(&app, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_read(&grant, &rel_path, max_bytes))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_write(
    app: tauri::AppHandle,
    root_id: String,
    rel_path: String,
    data_b64: String,
    create_parents: Option<bool>,
) -> Result<omtn_agent::FsWriteOut, String> {
    let grant = grant_for_root(&app, &root_id).await?;
    tokio::task::spawn_blocking(move || {
        omtn_agent::fs_write(
            &grant,
            &rel_path,
            &data_b64,
            create_parents.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_list(
    app: tauri::AppHandle,
    root_id: String,
    rel_path: String,
) -> Result<Vec<omtn_agent::FsListEntry>, String> {
    let grant = grant_for_root(&app, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_list(&grant, &rel_path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_glob(
    app: tauri::AppHandle,
    root_id: String,
    pattern: String,
    limit: Option<usize>,
) -> Result<Vec<String>, String> {
    let grant = grant_for_root(&app, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_glob(&grant, &pattern, limit))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_delete(
    app: tauri::AppHandle,
    root_id: String,
    rel_path: String,
) -> Result<(), String> {
    let grant = grant_for_root(&app, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_delete(&grant, &rel_path))
        .await
        .map_err(|e| e.to_string())?
}

// ---------- §5.3 agent_mcp_* — symmetric stubs ----------
//
// No MCP process surface on mobile (§5.0/§5.4 mcp=false). The stubs keep
// the wire shape symmetric with omtn-desktop (same args accepted, clean
// "not supported" error) so omta feature-detection and any stale caller
// get a predictable answer instead of an ACL failure.

const MCP_NOT_SUPPORTED: &str = "agent mcp is not supported on this mobile shell";

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_registry_add(
    _name: String,
    _command: String,
    _args: Vec<String>,
    _env: std::collections::BTreeMap<String, String>,
    _cwd: Option<String>,
) -> Result<(), String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_registry_list() -> Result<Vec<serde_json::Value>, String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_registry_remove(_name: String) -> Result<(), String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_spawn(_server_name: String, _instance_id: String) -> Result<(), String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_send(_instance_id: String, _line: String) -> Result<(), String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_close(_instance_id: String) -> Result<(), String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_list() -> Result<Vec<serde_json::Value>, String> {
    Err(MCP_NOT_SUPPORTED.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_secret_store_is_a_registered_sensitive_confirm_kind() {
        let kinds = crate::omtn_confirm::SENSITIVE_CONFIRM_KINDS;
        assert!(kinds.contains(&SECRET_CONFIRM_KIND));
        // Floor: the P2/P4 kinds (agent-fs-grant, agent-mcp-server) are
        // desktop-only gates but live in the shared confirm module — kinds
        // must never silently shrink here either.
        assert!(kinds.len() >= 8, "kinds must not shrink: {kinds:?}");
    }

    /// The blob key must stay unreachable through the JS storage bridge —
    /// the renderer may not read or write agent secrets.
    #[tokio::test]
    async fn agent_secrets_key_is_not_on_the_storage_bridge() {
        let err = crate::validate_storage_bridge_key(AGENT_SECRETS_KEY)
            .expect_err("agent secrets key must not be bridge-writable");
        assert!(err.contains("storage key not allowed"), "unexpected: {err}");
    }

    /// Same bridge protection for the fs grant blob: which directories the
    /// agent may touch is security-sensitive state.
    #[tokio::test]
    async fn agent_fs_grants_key_is_not_on_the_storage_bridge() {
        let err = crate::validate_storage_bridge_key(AGENT_FS_GRANTS_KEY)
            .expect_err("agent fs grants key must not be bridge-writable");
        assert!(err.contains("storage key not allowed"), "unexpected: {err}");
    }

    /// §5.0: mobile returns symmetric "not supported" stubs — custom-path
    /// grants and grant removal are desktop concepts, and the whole MCP
    /// family is desktop-only. These are unconditional (device AND host),
    /// so the assertions run wherever the crate compiles.
    #[tokio::test]
    async fn fs_custom_grants_and_mcp_family_return_symmetric_stubs() {
        let err = agent_fs_grant_add("/custom/path".to_string(), "read".to_string())
            .await
            .expect_err("custom grants are not supported on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_fs_grant_remove("abcd1234".to_string())
            .await
            .expect_err("grant removal is not supported on mobile");
        assert!(err.contains("not supported"), "{err}");
        let env = std::collections::BTreeMap::new();
        let err = agent_mcp_registry_add(
            "srv".to_string(),
            "/usr/local/bin/mcp".to_string(),
            vec![],
            env,
            None,
        )
        .await
        .expect_err("mcp registry add is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_mcp_registry_remove("srv".to_string())
            .await
            .expect_err("mcp registry remove is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_mcp_spawn("srv".to_string(), "inst".to_string())
            .await
            .expect_err("mcp spawn is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_mcp_registry_list()
            .await
            .expect_err("mcp registry list is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_mcp_send("inst".to_string(), "{}".to_string())
            .await
            .expect_err("mcp send is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_mcp_close("inst".to_string())
            .await
            .expect_err("mcp close is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
        let err = agent_mcp_list()
            .await
            .expect_err("mcp list is a stub on mobile");
        assert!(err.contains("not supported"), "{err}");
    }

    /// Host builds have no device storage: the workspace grant reports the
    /// gap instead of pretending a grant exists (the fs op commands all go
    /// through it, so one assertion covers the family). On device the
    /// backend is real — nothing to assert here.
    #[tokio::test]
    async fn host_workspace_grant_reports_device_only_gap() {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        return;
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            // No AppHandle exists on host tests; exercise the same failure
            // through the store backend the workspace path depends on.
            let err = load_store_bytes(AGENT_FS_GRANTS_KEY)
                .expect_err("host store access must fail loudly");
            assert!(
                err.contains("only available on device"),
                "unexpected: {err}"
            );
        }
    }

    /// The digest binds every field: a different name, value, or origin set
    /// must not ride one approval.
    #[test]
    fn approval_digest_is_bound_to_the_full_change() {
        let origins = vec!["https://a.test".to_string()];
        let base = agent_secret_change_digest("set", "k", Some("v"), &origins);
        assert_eq!(
            base,
            agent_secret_change_digest("set", "k", Some("v"), &origins)
        );
        assert_ne!(
            base,
            agent_secret_change_digest("set", "k2", Some("v"), &origins)
        );
        assert_ne!(
            base,
            agent_secret_change_digest("set", "k", Some("v2"), &origins)
        );
        assert_ne!(
            base,
            agent_secret_change_digest("set", "k", Some("v"), &["https://b.test".to_string()])
        );
        assert_ne!(base, agent_secret_change_digest("remove", "k", None, &[]));
    }

    /// One approval = one change, only for the approved content, and a
    /// stale approval is not a standing window (export-approval template).
    #[test]
    fn approval_slot_is_single_use_bound_and_expires() {
        use std::time::{Duration, Instant};
        let origins = vec!["https://a.test".to_string()];
        let digest = agent_secret_change_digest("set", "k", Some("v"), &origins);
        let other = agent_secret_change_digest("set", "k", Some("other"), &origins);
        *agent_secret_approval_store().lock().unwrap() = None;
        assert!(!take_fresh_agent_secret_approval(&digest));
        grant_agent_secret_approval(digest);
        // Mismatched content burns the slot without granting.
        assert!(!take_fresh_agent_secret_approval(&other));
        assert!(!take_fresh_agent_secret_approval(&digest));
        grant_agent_secret_approval(digest);
        assert!(take_fresh_agent_secret_approval(&digest));
        assert!(!take_fresh_agent_secret_approval(&digest));
        // Stale approval left in the slot must not count.
        *agent_secret_approval_store().lock().unwrap() = Some((
            Instant::now() - Duration::from_secs(AGENT_SECRET_APPROVAL_TTL_SECS + 1),
            digest,
        ));
        assert!(!take_fresh_agent_secret_approval(&digest));
        assert!(agent_secret_approval_store().lock().unwrap().is_none());
    }

    /// Without a secret_name the command refuses before touching the store
    /// — the origin pin is not optional in P1a.
    #[tokio::test]
    async fn http_fetch_requires_a_secret_name() {
        let req = HttpFetchReq {
            request_id: "r1".to_string(),
            url: "https://api.example.com/v1".to_string(),
            method: "GET".to_string(),
            headers: Default::default(),
            body_b64: None,
            secret_name: None,
            secret_scheme: None,
            headers_only: false,
        };
        let err = validated_fetch_with_secret(req)
            .await
            .expect_err("a secret-less fetch must be rejected");
        assert!(err.contains("requires secret_name"), "unexpected: {err}");
    }

    /// Host builds have no device storage: the store read reports the gap
    /// instead of pretending an empty store (which would silently succeed
    /// list and fake-confirm sets).
    #[tokio::test]
    async fn host_store_read_reports_device_only_gap() {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        return; // on device the backend is real; nothing to assert here
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let err = read_store().await.expect_err("host read must fail loudly");
            assert!(
                err.contains("only available on device"),
                "unexpected: {err}"
            );
        }
    }
}
