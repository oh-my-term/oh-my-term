//! omt agent native command family for omtn-desktop (agent-harness contract
//! §5.1 secrets + http_fetch, §5.2 fs, §5.3 mcp). Shared logic lives in
//! `crates/omtn_agent.rs` (included via `#[path]` from main.rs); this file
//! owns the desktop-side pieces:
//!
//! * the secret store file — `~/.config/oh-my-term/agent-secrets.json`,
//!   sibling of desktop.json, written 0600 + atomically (credentials at
//!   rest; the file never leaves the user's config dir);
//! * the fs grant store — `agent-fs-grants.json`, same dir, same 0600
//!   atomic-write discipline (which directories the agent may touch is
//!   security-sensitive state, not workspace content);
//! * the MCP registry — `agent-mcp-registry.json`, same treatment. NEVER
//!   workspace content: the workspace is agent-writable, and a registry the
//!   agent can edit is a self-escalation primitive (§5.3);
//! * the sensitive-confirm wiring (kinds `agent-secret-store`,
//!   `agent-fs-grant`, `agent-mcp-server`): the confirm view shows exactly
//!   the security boundary — allowed_origins for a secret, the full path +
//!   mode for a grant, name + command + args for an MCP server. Desktop
//!   parks the gated command on the confirm waiter; `native_confirm_resolve`
//!   applies;
//! * `agent_http_fetch` / `agent_http_cancel` — validation + in-flight guard,
//!   then the shared driver emits `agent-http:<id>:chunk|done|error`. P1a
//!   policy: every fetch must spend a stored secret, so the origin pin always
//!   applies (a no-secret fetch would be an arbitrary readable-egress
//!   primitive for any page inside a terminal window);
//! * `agent_mcp_spawn/send/close/list` — the registry-driven process
//!   surface; spawn itself is NOT a sensitive-confirm (it only accepts
//!   registry names the user already confirmed at registry_add time).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use omtn_agent::{AgentSecret, HttpFetchReq, SecretStore, ValidatedFetch, ValidatedSecretSet};

use crate::omtn_agent;
use crate::omtn_confirm;

/// Sensitive-confirm kind for storing/destroying an agent credential.
pub const SECRET_CONFIRM_KIND: &str = "agent-secret-store";
/// Sensitive-confirm kind for granting/withdrawing an agent fs root.
pub const FS_GRANT_CONFIRM_KIND: &str = "agent-fs-grant";
/// Sensitive-confirm kind for registering/removing an MCP server command.
#[cfg(any(feature = "agent-mcp", test))]
pub const MCP_SERVER_CONFIRM_KIND: &str = "agent-mcp-server";

/// Managed state for the agent command family.
#[derive(Default)]
pub struct AgentState {
    /// In-flight `agent_http_fetch` request ids and their cancellation
    /// channels. The native webview label is stored with each id so one
    /// terminal window cannot cancel another window's request.
    pub http: Arc<omtn_agent::HttpRequestTable>,
    /// Live MCP process instances (§5.3), shared with the spawned drivers.
    #[cfg(feature = "agent-mcp")]
    pub mcp: Arc<omtn_agent::mcp::McpInstanceTable>,
}

// Issue #18: every profile owns its agent stores. The legacy `"default"`
// profile keeps the historical top-level files; new profiles use
// `<config>/oh-my-term/profiles/<id>/agent-*.json`. A secret stored for one
// server must never be spendable, listable or removable from another.
fn secrets_path_for(profile_id: &str) -> Option<PathBuf> {
    Some(crate::profile_state_dir(profile_id)?.join("agent-secrets.json"))
}

fn fs_grants_path_for(profile_id: &str) -> Option<PathBuf> {
    Some(crate::profile_state_dir(profile_id)?.join("agent-fs-grants.json"))
}

#[cfg(any(feature = "agent-mcp", test))]
fn mcp_registry_path_for(profile_id: &str) -> Option<PathBuf> {
    Some(crate::profile_state_dir(profile_id)?.join("agent-mcp-registry.json"))
}

/// Read the store; a missing file is an empty store.
fn read_store_from(path: &Path) -> Result<SecretStore, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => SecretStore::from_json_bytes(text.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SecretStore::default()),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Atomic 0600 write (per-write temp + fsync + rename), mirroring main.rs's
/// `write_config`; the explicit mode matters because these files hold
/// credentials and security-sensitive agent state. On Windows the
/// user-profile config dir's ACLs confine it.
pub(crate) fn write_bytes_0600(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // Per-write temp name (same rationale as write_config: concurrent
    // writers must not clobber each other mid-write).
    let temporary = path.with_extension(format!(
        "json.tmp.{}-{}",
        std::process::id(),
        WRITE_SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)
                .map_err(|e| format!("create {}: {e}", temporary.display()))?
        };
        #[cfg(not(unix))]
        let mut file = std::fs::File::create(&temporary)
            .map_err(|e| format!("create {}: {e}", temporary.display()))?;
        std::io::Write::write_all(&mut file, bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&temporary, path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn write_store_to(path: &Path, store: &SecretStore) -> Result<(), String> {
    write_bytes_0600(path, &store.to_json_bytes()?)
}

/// Serializes read-modify-write cycles on the store files (two terminal
/// windows setting different agent state concurrently). One lock for all
/// three files is enough — mutations are rare and human-paced.
fn store_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

// Async + spawn_blocking: file I/O must stay off the main thread (see the
// omta_ready comment in main.rs for the frozen-UI failure mode).

async fn read_store(profile_id: &str) -> Result<SecretStore, String> {
    let path = secrets_path_for(profile_id).ok_or("no config dir")?;
    tokio::task::spawn_blocking(move || read_store_from(&path))
        .await
        .map_err(|e| e.to_string())?
}

async fn mutate_store<R, F>(profile_id: &str, f: F) -> Result<R, String>
where
    F: FnOnce(&mut SecretStore) -> Result<R, String> + Send + 'static,
    R: Send + 'static,
{
    let path = secrets_path_for(profile_id).ok_or("no config dir")?;
    tokio::task::spawn_blocking(move || {
        let _guard = store_lock().lock().unwrap();
        let mut store = read_store_from(&path)?;
        let out = f(&mut store)?;
        write_store_to(&path, &store)?;
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn apply_secret_set(profile_id: &str, record: &ValidatedSecretSet) -> Result<(), String> {
    let name = record.name.clone();
    let secret = AgentSecret {
        value: record.value.clone(),
        allowed_origins: record.allowed_origins.clone(),
    };
    mutate_store(profile_id, move |store| {
        store.set(&name, secret);
        Ok(())
    })
    .await
}

async fn apply_secret_remove(profile_id: &str, name: &str) -> Result<(), String> {
    let name = name.to_string();
    mutate_store(profile_id, move |store| {
        store
            .remove(&name)
            .map(|_| ())
            .ok_or_else(|| format!("no such agent secret: {name}"))
    })
    .await
}

// ---------- §5.2 fs grant store (same file discipline as the secrets) ----------

fn read_grants_from(path: &Path) -> Result<omtn_agent::FsGrantStore, String> {
    match std::fs::read(path) {
        Ok(bytes) => omtn_agent::FsGrantStore::from_json_bytes(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(omtn_agent::FsGrantStore::default())
        }
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

async fn read_grants(profile_id: &str) -> Result<omtn_agent::FsGrantStore, String> {
    let path = fs_grants_path_for(profile_id).ok_or("no config dir")?;
    tokio::task::spawn_blocking(move || read_grants_from(&path))
        .await
        .map_err(|e| e.to_string())?
}

async fn mutate_grants<R, F>(profile_id: &str, f: F) -> Result<R, String>
where
    F: FnOnce(&mut omtn_agent::FsGrantStore) -> Result<R, String> + Send + 'static,
    R: Send + 'static,
{
    let path = fs_grants_path_for(profile_id).ok_or("no config dir")?;
    tokio::task::spawn_blocking(move || {
        let _guard = store_lock().lock().unwrap();
        let mut store = read_grants_from(&path)?;
        let out = f(&mut store)?;
        write_bytes_0600(&path, &store.to_json_bytes()?)?;
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) async fn grant_for_root(profile_id: &str, root_id: &str) -> Result<omtn_agent::FsGrant, String> {
    read_grants(profile_id)
        .await?
        .get(root_id)
        .cloned()
        .ok_or_else(|| format!("no such agent fs grant: {root_id}"))
}

async fn apply_fs_grant_add(profile_id: &str, record: &omtn_agent::ValidatedFsGrant) -> Result<(), String> {
    let root_id = record.root_id.clone();
    let grant = omtn_agent::FsGrant {
        path: record.path.clone(),
        mode: record.mode,
    };
    mutate_grants(profile_id, move |store| {
        if store.len() >= omtn_agent::MAX_FS_GRANTS && store.get(&root_id).is_none() {
            return Err(format!(
                "too many agent fs grants (max {})",
                omtn_agent::MAX_FS_GRANTS
            ));
        }
        store.set(&root_id, grant);
        Ok(())
    })
    .await
}

async fn apply_fs_grant_remove(profile_id: &str, root_id: &str) -> Result<(), String> {
    let root_id = root_id.to_string();
    mutate_grants(profile_id, move |store| {
        store
            .remove(&root_id)
            .map(|_| ())
            .ok_or_else(|| format!("no such agent fs grant: {root_id}"))
    })
    .await
}

// ---------- §5.3 mcp registry store (same discipline; never workspace) ----------

#[cfg(feature = "agent-mcp")]
fn read_registry_from(path: &Path) -> Result<omtn_agent::mcp::McpRegistry, String> {
    match std::fs::read(path) {
        Ok(bytes) => omtn_agent::mcp::McpRegistry::from_json_bytes(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(omtn_agent::mcp::McpRegistry::default())
        }
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

#[cfg(feature = "agent-mcp")]
async fn read_registry(profile_id: &str) -> Result<omtn_agent::mcp::McpRegistry, String> {
    let path = mcp_registry_path_for(profile_id).ok_or("no config dir")?;
    tokio::task::spawn_blocking(move || read_registry_from(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(feature = "agent-mcp")]
async fn mutate_registry<R, F>(profile_id: &str, f: F) -> Result<R, String>
where
    F: FnOnce(&mut omtn_agent::mcp::McpRegistry) -> Result<R, String> + Send + 'static,
    R: Send + 'static,
{
    let path = mcp_registry_path_for(profile_id).ok_or("no config dir")?;
    tokio::task::spawn_blocking(move || {
        let _guard = store_lock().lock().unwrap();
        let mut registry = read_registry_from(&path)?;
        let out = f(&mut registry)?;
        write_bytes_0600(&path, &registry.to_json_bytes()?)?;
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(feature = "agent-mcp")]
async fn apply_mcp_registry_add(profile_id: &str, entry: &omtn_agent::mcp::McpServerEntry) -> Result<(), String> {
    let entry = entry.clone();
    mutate_registry(profile_id, move |registry| {
        if registry.len() >= omtn_agent::mcp::MAX_MCP_SERVERS && registry.get(&entry.name).is_none()
        {
            return Err(format!(
                "too many registered mcp servers (max {})",
                omtn_agent::mcp::MAX_MCP_SERVERS
            ));
        }
        registry.set(entry);
        Ok(())
    })
    .await
}

#[cfg(feature = "agent-mcp")]
async fn apply_mcp_registry_remove(profile_id: &str, name: &str) -> Result<(), String> {
    let name = name.to_string();
    mutate_registry(profile_id, move |registry| {
        registry
            .remove(&name)
            .map(|_| ())
            .ok_or_else(|| format!("no such mcp server: {name}"))
    })
    .await
}

/// Park on the confirm waiter (desktop template: `omta_update_set_config`).
/// Returns when the resolve path applied (or refused) the change.
async fn park_on_confirmation(app: &tauri::AppHandle, token: &str) -> Result<(), String> {
    let rx = crate::confirm_store().attach_waiter(token)?;
    crate::set_active_confirm_token(Some(token.to_string()));
    crate::open_sensitive_confirm_window(app, token)?;
    crate::wait_for_confirm_decision(app, rx, "agent change declined or not applied").await
}

// rename_all = "snake_case": the omta agent bridge (web/src/js/agent/
// provider.js) invokes with snake_case keys (request_id/secret_name/...),
// matching the contract signatures — not tauri's camelCase default.
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_secret_set(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
    value: String,
    allowed_origins: Vec<String>,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let record = omtn_agent::validate_secret_set(&name, &value, &allowed_origins)?;
    let existing = read_store(&profile_id).await?.get(&record.name).cloned();
    let existing_desc = existing
        .as_ref()
        .map(|s| omtn_agent::secret_descriptor(&s.value, &s.allowed_origins));
    let incoming_desc = omtn_agent::secret_descriptor(&record.value, &record.allowed_origins);
    let token = crate::confirm_store().prepare(
        existing_desc.as_deref(),
        &incoming_desc,
        omtn_confirm::ConfirmRequest {
            kind: SECRET_CONFIRM_KIND.to_string(),
            title: "nc_secret_store_title".to_string(),
            message: "nc_secret_store_message".to_string(),
            fields: vec![
                omtn_confirm::ConfirmField {
                    label: "nc_secret_name".to_string(),
                    value: record.name.clone(),
                    value_is_key: false,
                },
                omtn_confirm::ConfirmField {
                    label: "nc_secret_origins".to_string(),
                    value: record.allowed_origins.join(", "),
                    value_is_key: false,
                },
                omtn_confirm::ConfirmField {
                    label: "nc_secret_change".to_string(),
                    value: if existing.is_some() {
                        "nc_secret_change_replace".to_string()
                    } else {
                        "nc_secret_change_new".to_string()
                    },
                    value_is_key: true,
                },
            ],
        },
        serde_json::json!({
            "action": "set",
            "profileId": profile_id.clone(),
            "name": record.name.clone(),
            "value": record.value.clone(),
            "allowedOrigins": record.allowed_origins.clone(),
        }),
    )?;
    let Some(token) = token else {
        // Identical re-set: nothing security-relevant changes, apply directly.
        return apply_secret_set(&profile_id, &record).await;
    };
    park_on_confirmation(&app, &token).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_secret_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    if !omtn_agent::valid_secret_name(&name) {
        return Err(format!("invalid agent secret name: {name:?}"));
    }
    if read_store(&profile_id).await?.get(&name).is_none() {
        return Err(format!("no such agent secret: {name}"));
    }
    // Destruction class (same bar as reset-identity): every removal confirms.
    // `name` is non-empty so prepare never treats this as unchanged.
    let token = crate::confirm_store()
        .prepare(
            Some(&name),
            "",
            omtn_confirm::ConfirmRequest {
                kind: SECRET_CONFIRM_KIND.to_string(),
                title: "nc_secret_remove_title".to_string(),
                message: "nc_secret_remove_message".to_string(),
                fields: vec![omtn_confirm::ConfirmField {
                    label: "nc_secret_name".to_string(),
                    value: name.clone(),
                    value_is_key: false,
                }],
            },
            serde_json::json!({"action": "remove", "profileId": profile_id.clone(), "name": name.clone()}),
        )?
        .ok_or_else(|| "agent secret removal requires confirmation".to_string())?;
    park_on_confirmation(&app, &token).await
}

/// Names only — there is deliberately no command that returns a value.
#[tauri::command]
pub async fn agent_secret_list(window: tauri::WebviewWindow) -> Result<Vec<String>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    Ok(read_store(&profile_id).await?.names())
}

/// Origin-bound presence check (`"allowed"` | `"origin_mismatch"` | `"absent"`).
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_secret_status(
    window: tauri::WebviewWindow,
    name: String,
    origin: String,
) -> Result<String, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    Ok(read_store(&profile_id)
        .await?
        .origin_status(&name, &origin)?
        .to_string())
}

/// Agent HTTP events are delivered ONLY to the window that started the
/// request. The renderer chooses its own request ids, so a process-wide
/// broadcast would let another profile's page listen on a guessed id and
/// receive a response produced with this profile's stored secret.
struct WindowScopedHttpEvents {
    app: tauri::AppHandle,
    window_label: String,
}

impl WindowScopedHttpEvents {
    fn emit(&self, suffix: &str, request_id: &str, payload: serde_json::Value) {
        crate::emit_to_window(
            &self.app,
            self.window_label.as_str(),
            &format!("agent-http:{request_id}:{suffix}"),
            payload,
        );
    }
}

impl omtn_agent::HttpFetchEvents for WindowScopedHttpEvents {
    fn chunk(&self, request_id: &str, data_b64: &str) {
        self.emit(
            "chunk",
            request_id,
            serde_json::json!({ "dataB64": data_b64 }),
        );
    }

    fn done(&self, request_id: &str, status: u16, headers: Vec<(String, String)>) {
        let headers: Vec<serde_json::Value> = headers
            .into_iter()
            .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
            .collect();
        self.emit(
            "done",
            request_id,
            serde_json::json!({ "status": status, "headers": headers }),
        );
    }

    fn error(&self, request_id: &str, message: &str) {
        self.emit(
            "error",
            request_id,
            serde_json::json!({ "message": message }),
        );
    }
}

/// Resolve the fetch against the secret store. When `public_fetch` is false
/// (the default for provider calls), every fetch must spend a stored secret so
/// its origin pin always applies. When `public_fetch` is explicitly true and no
/// secret is requested, validate the request without attaching any secret so
/// Osan's user-approved `http_fetch` tool can reach arbitrary public endpoints
/// via the native egress stack (bypassing WebView CORS).
async fn validated_fetch_with_secret(
    profile_id: &str,
    req: HttpFetchReq,
    public_fetch: bool,
) -> Result<ValidatedFetch, String> {
    if public_fetch && req.secret_name.is_none() && req.secret_scheme.is_none() {
        return omtn_agent::validate_fetch(req, None);
    }
    let secret_name = req.secret_name.clone().ok_or_else(|| {
        "agent_http_fetch requires secret_name — store a secret and pin its allowed_origins first"
            .to_string()
    })?;
    let scheme = req.secret_scheme.clone().ok_or_else(|| {
        "agent_http_fetch requires secret_scheme when secret_name is set".to_string()
    })?;
    let store = read_store(profile_id).await?;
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
    let profile_id = crate::require_window_profile(&window)?.id;
    let owner = window.label().to_string();
    let cancel = state
        .http
        .reserve_scoped(&profile_id, &request_id, &owner)?;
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
    let spec = match validated_fetch_with_secret(&profile_id, req, public_fetch.unwrap_or(false)).await {
        Ok(spec) => spec,
        Err(error) => {
            state.http.release_scoped(&profile_id, &request_id, &owner);
            return Err(error);
        }
    };
    let events = WindowScopedHttpEvents {
        app,
        window_label: owner.clone(),
    };
    let http = state.http.clone();
    tokio::spawn(async move {
        omtn_agent::drive_http_fetch_with_cancel(
            &events,
            spec,
            cancel,
            crate::proxy_config::egress_for_updater_for(&profile_id), // #3 §4: per-profile egress
        )
        .await;
        http.release_scoped(&profile_id, &request_id, &owner);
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
    let profile_id = crate::require_window_profile(&window)?.id;
    let owner = window.label().to_string();
    match state.http.cancel_scoped(&profile_id, &request_id, &owner) {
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

/// Grant the agent access to a directory. First set and every change go
/// through sensitive-confirm "agent-fs-grant" — the confirm view shows the
/// full canonical path + mode, because the path IS the boundary. An
/// identical re-grant applies directly (idempotent).
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_grant_add(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    path: String,
    mode: String,
) -> Result<omtn_agent::FsGrantInfo, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    // canonicalize is blocking I/O — keep it off the async runtime threads.
    let record =
        tokio::task::spawn_blocking(move || omtn_agent::validate_fs_grant_add(&path, &mode))
            .await
            .map_err(|e| e.to_string())??;
    let existing = read_grants(&profile_id).await?.get(&record.root_id).cloned();
    let existing_desc = existing
        .as_ref()
        .map(|grant| omtn_agent::fs_grant_descriptor(&grant.path, grant.mode));
    let incoming_desc = omtn_agent::fs_grant_descriptor(&record.path, record.mode);
    let token = crate::confirm_store().prepare(
        existing_desc.as_deref(),
        &incoming_desc,
        omtn_confirm::ConfirmRequest {
            kind: FS_GRANT_CONFIRM_KIND.to_string(),
            title: "nc_fs_grant_title".to_string(),
            message: "nc_fs_grant_message".to_string(),
            fields: vec![
                omtn_confirm::ConfirmField {
                    label: "nc_fs_dir".to_string(),
                    value: record.path.clone(),
                    value_is_key: false,
                },
                omtn_confirm::ConfirmField {
                    label: "nc_fs_mode".to_string(),
                    value: match record.mode {
                        omtn_agent::FsGrantMode::Read => "nc_fs_mode_ro".to_string(),
                        omtn_agent::FsGrantMode::ReadWrite => "nc_fs_mode_rw".to_string(),
                    },
                    value_is_key: true,
                },
                omtn_confirm::ConfirmField {
                    label: "nc_fs_change".to_string(),
                    value: if existing.is_some() {
                        "nc_fs_change_replace".to_string()
                    } else {
                        "nc_fs_change_new".to_string()
                    },
                    value_is_key: true,
                },
            ],
        },
        serde_json::json!({
            "action": "add",
            "profileId": profile_id.clone(),
            "path": record.path.clone(),
            "mode": record.mode.as_str(),
        }),
    )?;
    if let Some(token) = token {
        park_on_confirmation(&app, &token).await?;
    } else {
        apply_fs_grant_add(&profile_id, &record).await?;
    }
    // Applied (directly or by the resolve path) — surface the grant handle.
    read_grants(&profile_id)
        .await?
        .info(&record.root_id)
        .ok_or_else(|| "agent fs grant missing after apply".to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_grant_list(
    window: tauri::WebviewWindow,
) -> Result<Vec<omtn_agent::FsGrantInfo>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    Ok(read_grants(&profile_id).await?.infos())
}

/// Withdraw a grant. Destruction class: every removal confirms (same bar as
/// secret removal); `root_id` is never empty so prepare cannot treat this
/// as unchanged.
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_grant_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    root_id: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    if !omtn_agent::valid_fs_root_id(&root_id) {
        return Err(format!("invalid agent fs root id: {root_id:?}"));
    }
    let grant = read_grants(&profile_id)
        .await?
        .get(&root_id)
        .cloned()
        .ok_or_else(|| format!("no such agent fs grant: {root_id}"))?;
    let token = crate::confirm_store()
        .prepare(
            Some(&omtn_agent::fs_grant_descriptor(&grant.path, grant.mode)),
            "",
            omtn_confirm::ConfirmRequest {
                kind: FS_GRANT_CONFIRM_KIND.to_string(),
                title: "nc_fs_remove_title".to_string(),
                message: "nc_fs_remove_message".to_string(),
                fields: vec![
                    omtn_confirm::ConfirmField {
                        label: "nc_fs_dir".to_string(),
                        value: grant.path.clone(),
                        value_is_key: false,
                    },
                    omtn_confirm::ConfirmField {
                        label: "nc_fs_root_id".to_string(),
                        value: root_id.clone(),
                        value_is_key: false,
                    },
                ],
            },
            serde_json::json!({"action": "remove", "profileId": profile_id.clone(), "root_id": root_id.clone()}),
        )?
        .ok_or_else(|| "agent fs grant removal requires confirmation".to_string())?;
    park_on_confirmation(&app, &token).await
}

/// The five leaf operations are pure mechanism (grant lookup + containment
/// checks in `crates/omtn_agent.rs`); the command layer only resolves the
/// grant and runs the op under spawn_blocking.

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_read(
    window: tauri::WebviewWindow,
    root_id: String,
    rel_path: String,
    max_bytes: Option<u64>,
) -> Result<omtn_agent::FsReadOut, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let grant = grant_for_root(&profile_id, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_read(&grant, &rel_path, max_bytes))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_write(
    window: tauri::WebviewWindow,
    root_id: String,
    rel_path: String,
    data_b64: String,
    create_parents: Option<bool>,
) -> Result<omtn_agent::FsWriteOut, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let grant = grant_for_root(&profile_id, &root_id).await?;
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
    window: tauri::WebviewWindow,
    root_id: String,
    rel_path: String,
) -> Result<Vec<omtn_agent::FsListEntry>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let grant = grant_for_root(&profile_id, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_list(&grant, &rel_path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_glob(
    window: tauri::WebviewWindow,
    root_id: String,
    pattern: String,
    limit: Option<usize>,
) -> Result<Vec<String>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let grant = grant_for_root(&profile_id, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_glob(&grant, &pattern, limit))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_fs_delete(
    window: tauri::WebviewWindow,
    root_id: String,
    rel_path: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let grant = grant_for_root(&profile_id, &root_id).await?;
    tokio::task::spawn_blocking(move || omtn_agent::fs_delete(&grant, &rel_path))
        .await
        .map_err(|e| e.to_string())?
}

// ---------- §5.2b agent_local_bash ----------

const LOCAL_BASH_DEFAULT_TIMEOUT_MS: u64 = 30_000;
const LOCAL_BASH_MAX_TIMEOUT_MS: u64 = 120_000;
const LOCAL_BASH_DEFAULT_MAX_BYTES: usize = 65_536;
const LOCAL_BASH_MAX_BYTES: usize = 262_144;

#[derive(Debug, Clone, serde::Serialize)]
pub struct LocalBashOut {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
    pub duration_ms: u64,
    pub cwd: String,
}

async fn read_bounded_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = n.min(max_bytes - out.len());
                    out.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (out, truncated)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn agent_local_bash(
    window: tauri::WebviewWindow,
    command: String,
    cwd: Option<String>,
    timeout_ms: Option<u64>,
    max_bytes: Option<usize>,
) -> Result<LocalBashOut, String> {
    let _profile_id = crate::require_window_profile(&window)?.id;
    if cfg!(feature = "app-store") {
        return Err("agent_local_bash is unavailable in App Store sandboxed builds".to_string());
    }
    let cmd_text = command.trim().to_string();
    if cmd_text.is_empty() {
        return Err("agent_local_bash: command is empty".to_string());
    }
    let eff_timeout = timeout_ms
        .unwrap_or(LOCAL_BASH_DEFAULT_TIMEOUT_MS)
        .clamp(1_000, LOCAL_BASH_MAX_TIMEOUT_MS);
    let eff_max_bytes = max_bytes
        .unwrap_or(LOCAL_BASH_DEFAULT_MAX_BYTES)
        .clamp(1_024, LOCAL_BASH_MAX_BYTES);

    let resolved_cwd = match cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let expanded = if let Some(rest) = raw.strip_prefix("~/") {
                dirs::home_dir()
                    .map(|h| h.join(rest))
                    .unwrap_or_else(|| std::path::PathBuf::from(raw))
            } else if raw == "~" {
                dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from(raw))
            } else {
                std::path::PathBuf::from(raw)
            };
            if !expanded.is_dir() {
                return Err(format!(
                    "agent_local_bash: cwd does not exist or is not a directory: {}",
                    expanded.display()
                ));
            }
            expanded
        }
        None => dirs::home_dir()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| std::path::PathBuf::from(".")),
    };

    let started = std::time::Instant::now();
    #[cfg(windows)]
    let mut child_cmd = {
        let mut c = tokio::process::Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &cmd_text]);
        c
    };
    #[cfg(not(windows))]
    let mut child_cmd = {
        let shell = if std::path::Path::new("/bin/bash").is_file() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        let mut c = tokio::process::Command::new(shell);
        c.args(["-lc", &cmd_text]);
        c
    };
    child_cmd
        .current_dir(&resolved_cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = child_cmd
        .spawn()
        .map_err(|e| format!("agent_local_bash spawn failed: {e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(p) => read_bounded_pipe(p, eff_max_bytes).await,
            None => (Vec::new(), false),
        }
    });
    let stderr_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(p) => read_bounded_pipe(p, eff_max_bytes).await,
            None => (Vec::new(), false),
        }
    });

    let mut timed_out = false;
    let status = match tokio::time::timeout(
        std::time::Duration::from_millis(eff_timeout),
        child.wait(),
    )
    .await
    {
        Ok(res) => res.ok(),
        Err(_) => {
            timed_out = true;
            let _ = child.kill().await;
            let _ = child.wait().await;
            None
        }
    };
    let (stdout_bytes, out_trunc) = stdout_task.await.unwrap_or_default();
    let (stderr_bytes, err_trunc) = stderr_task.await.unwrap_or_default();
    Ok(LocalBashOut {
        exit_code: status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
        truncated: out_trunc || err_trunc,
        duration_ms: started.elapsed().as_millis() as u64,
        cwd: resolved_cwd.to_string_lossy().into_owned(),
    })
}

// ---------- §5.3 agent_mcp_* ----------

/// Rows the native confirmation shows for an MCP registration: everything
/// the stored entry pins. `cwd` is part of "the command being registered" —
/// it decides how that command resolves relative paths — but it used to ride
/// only in the descriptor, so changing it asked again without showing what
/// changed (issue #16 W8-08). Pure, so the view is unit-testable.
///
/// `args` and `env` are shown as JSON — one element per pair of quotes — so
/// the boundaries the process will actually get are visible: joined with
/// spaces or commas, `["a", "b c"]` and `["a b", "c"]` read alike, and an
/// empty argument disappears (issue #16, review round 3 ②).
#[cfg(feature = "agent-mcp")]
fn mcp_confirm_fields(
    entry: &omtn_agent::mcp::McpServerEntry,
    replaces_existing: bool,
) -> Vec<omtn_confirm::ConfirmField> {
    // User-supplied text is literal data; only "(none)" / the change note are
    // dictionary keys (never inferred from the value — see ConfirmField).
    let args_json = serde_json::to_string(&entry.args).unwrap_or_default();
    let env_json = serde_json::to_string(&entry.env).unwrap_or_default();
    vec![
        omtn_confirm::ConfirmField {
            label: "nc_mcp_name".to_string(),
            value: entry.name.clone(),
            value_is_key: false,
        },
        omtn_confirm::ConfirmField {
            label: "nc_mcp_command".to_string(),
            value: entry.command.clone(),
            value_is_key: false,
        },
        omtn_confirm::ConfirmField {
            label: "nc_mcp_args".to_string(),
            value: if entry.args.is_empty() {
                "nc_value_none".to_string()
            } else {
                args_json
            },
            value_is_key: entry.args.is_empty(),
        },
        omtn_confirm::ConfirmField {
            label: "nc_mcp_env".to_string(),
            value: if entry.env.is_empty() {
                "nc_value_none".to_string()
            } else {
                env_json
            },
            value_is_key: entry.env.is_empty(),
        },
        omtn_confirm::ConfirmField {
            label: "nc_mcp_cwd".to_string(),
            value: entry.cwd.clone().unwrap_or_else(|| "nc_value_none".to_string()),
            value_is_key: entry.cwd.is_none(),
        },
        omtn_confirm::ConfirmField {
            label: "nc_mcp_change".to_string(),
            value: if replaces_existing {
                "nc_mcp_change_replace".to_string()
            } else {
                "nc_mcp_change_new".to_string()
            },
            value_is_key: true,
        },
    ]
}

/// Register an MCP server. First set and every change confirm (kind
/// "agent-mcp-server"): registering a command omtn will SPAWN as this user
/// is code-execution-by-proxy, so the confirm shows name + command + args +
/// env + cwd and the stored entry pins the command's sha256 (a changed
/// command asks again). An identical re-add applies directly.
#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_registry_add(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
    command: String,
    args: Vec<String>,
    env: std::collections::BTreeMap<String, String>,
    cwd: Option<String>,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let entry =
        omtn_agent::mcp::validate_mcp_registry_add(&name, &command, &args, &env, cwd.as_deref())?;
    let existing = read_registry(&profile_id).await?.get(&name).cloned();
    let existing_desc = existing
        .as_ref()
        .map(omtn_agent::mcp::mcp_server_descriptor);
    let incoming_desc = omtn_agent::mcp::mcp_server_descriptor(&entry);
    let token = crate::confirm_store().prepare(
        existing_desc.as_deref(),
        &incoming_desc,
        omtn_confirm::ConfirmRequest {
            kind: MCP_SERVER_CONFIRM_KIND.to_string(),
            title: "nc_mcp_add_title".to_string(),
            message: "nc_mcp_add_message".to_string(),
            fields: mcp_confirm_fields(&entry, existing.is_some()),
        },
        serde_json::json!({
            "action": "add",
            "profileId": profile_id.clone(),
            "name": entry.name.clone(),
            "command": entry.command.clone(),
            "args": entry.args.clone(),
            "env": entry.env.clone(),
            "cwd": entry.cwd.clone(),
        }),
    )?;
    if let Some(token) = token {
        park_on_confirmation(&app, &token).await
    } else {
        apply_mcp_registry_add(&profile_id, &entry).await
    }
}

#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_registry_list(
    window: tauri::WebviewWindow,
) -> Result<Vec<omtn_agent::mcp::McpServerEntry>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    Ok(read_registry(&profile_id).await?.entries())
}

/// Remove a registration. Destruction class: every removal confirms (same
/// bar as secret/grant removal).
#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_registry_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    name: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    if !omtn_agent::mcp::valid_mcp_name(&name) {
        return Err(format!("invalid mcp server name: {name:?}"));
    }
    let existing = read_registry(&profile_id)
        .await?
        .get(&name)
        .cloned()
        .ok_or_else(|| format!("no such mcp server: {name}"))?;
    let token = crate::confirm_store()
        .prepare(
            Some(&name),
            "",
            omtn_confirm::ConfirmRequest {
                kind: MCP_SERVER_CONFIRM_KIND.to_string(),
                title: "nc_mcp_remove_title".to_string(),
                message: "nc_mcp_remove_message".to_string(),
                fields: vec![
                    omtn_confirm::ConfirmField {
                        label: "nc_mcp_name".to_string(),
                        value: name.clone(),
                        value_is_key: false,
                    },
                    omtn_confirm::ConfirmField {
                        label: "nc_mcp_command".to_string(),
                        value: existing.command.clone(),
                        value_is_key: false,
                    },
                ],
            },
            serde_json::json!({"action": "remove", "profileId": profile_id.clone(), "name": name.clone()}),
        )?
        .ok_or_else(|| "mcp server removal requires confirmation".to_string())?;
    park_on_confirmation(&app, &token).await
}

/// Spawn a registered server. NOT a sensitive-confirm itself: it only
/// accepts registry names, and everything about the command was confirmed
/// at registry_add time (spawn accepts nothing the agent can vary).
/// Issue #18: live MCP processes are per-profile. Ownership is the full
/// (profile_id, instance_id) pair inside the table, so one window can only
/// address its own processes; the renderer keeps its original instance id.
#[cfg(feature = "agent-mcp")]
struct ProfileMcpEvents {
    app: tauri::AppHandle,
    window_label: String,
}

#[cfg(feature = "agent-mcp")]
impl ProfileMcpEvents {
    fn emit(&self, suffix: &str, instance_id: &str, payload: serde_json::Value) {
        crate::emit_to_window(
            &self.app,
            self.window_label.as_str(),
            &format!("agent-mcp:{instance_id}:{suffix}"),
            payload,
        );
    }
}

#[cfg(feature = "agent-mcp")]
impl omtn_agent::mcp::McpEvents for ProfileMcpEvents {
    fn stdout(&self, instance_id: &str, data_b64: &str) {
        self.emit(
            "stdout",
            instance_id,
            serde_json::json!({ "dataB64": data_b64 }),
        );
    }

    fn stderr(&self, instance_id: &str, data_b64: &str) {
        self.emit(
            "stderr",
            instance_id,
            serde_json::json!({ "dataB64": data_b64 }),
        );
    }

    fn exit(&self, instance_id: &str, code: i32) {
        self.emit("exit", instance_id, serde_json::json!({ "code": code }));
    }
}

#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_spawn(
    app: tauri::AppHandle,
    state: tauri::State<'_, AgentState>,
    window: tauri::WebviewWindow,
    server_name: String,
    instance_id: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let stored = read_registry(&profile_id)
        .await?
        .get(&server_name)
        .cloned()
        .ok_or_else(|| {
            format!(
                "no such mcp server: {server_name} (register it with agent_mcp_registry_add first)"
            )
        })?;
    // Re-validate: the registry is a file on disk, and a hand-edited entry
    // must never reach tokio::process unvalidated.
    let entry = omtn_agent::mcp::validate_mcp_registry_add(
        &stored.name,
        &stored.command,
        &stored.args,
        &stored.env,
        stored.cwd.as_deref(),
    )?;
    if !omtn_agent::mcp::valid_mcp_instance_id(&instance_id) {
        return Err("invalid mcp instance id".to_string());
    }
    let events: std::sync::Arc<dyn omtn_agent::mcp::McpEvents> =
        std::sync::Arc::new(ProfileMcpEvents {
            app,
            window_label: window.label().to_string(),
        });
    omtn_agent::mcp::mcp_spawn(
        events,
        state.mcp.clone(),
        &entry,
        &profile_id,
        &instance_id,
    )
    .await
}

#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_send(
    state: tauri::State<'_, AgentState>,
    window: tauri::WebviewWindow,
    instance_id: String,
    line: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    omtn_agent::mcp::mcp_send_line(&state.mcp, &profile_id, &instance_id, &line).await
}

#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_close(
    state: tauri::State<'_, AgentState>,
    window: tauri::WebviewWindow,
    instance_id: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    omtn_agent::mcp::mcp_close_instance(&state.mcp, &profile_id, &instance_id).await
}

#[cfg(feature = "agent-mcp")]
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_mcp_list(
    state: tauri::State<'_, AgentState>,
    window: tauri::WebviewWindow,
) -> Result<Vec<omtn_agent::mcp::McpInstanceInfo>, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    Ok(state.mcp.list_for(&profile_id))
}

/// Apply an approved agent-secret change — called from
/// `native_confirm_resolve` (the gated commands never apply themselves).
/// The payload was built by THIS module at prepare time; fields are
/// re-validated before touching the store.
pub async fn apply_confirmed_secret_change(payload: &serde_json::Value) -> Result<(), String> {
    let profile_id = payload["profileId"]
        .as_str()
        .ok_or_else(|| "missing profileId in pending change".to_string())?
        .to_string();
    let action = payload["action"]
        .as_str()
        .ok_or_else(|| "missing action in pending agent secret change".to_string())?;
    let name = payload["name"]
        .as_str()
        .ok_or_else(|| "missing name in pending agent secret change".to_string())?;
    match action {
        "set" => {
            let value = payload["value"]
                .as_str()
                .ok_or_else(|| "missing value in pending agent secret change".to_string())?;
            let origins: Vec<String> = payload["allowedOrigins"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .ok_or_else(|| {
                    "missing allowedOrigins in pending agent secret change".to_string()
                })?;
            let record = omtn_agent::validate_secret_set(name, value, &origins)?;
            apply_secret_set(&profile_id, &record).await
        }
        "remove" => apply_secret_remove(&profile_id, name).await,
        other => Err(format!("unknown agent secret change action: {other}")),
    }
}

/// Apply an approved agent-fs grant change — called from
/// `native_confirm_resolve` under kind "agent-fs-grant" (the gated commands
/// never apply themselves). Fields are re-validated (canonicalize again) so
/// a grant can only ever land on the directory the confirm view showed.
pub async fn apply_confirmed_fs_change(payload: &serde_json::Value) -> Result<(), String> {
    let profile_id = payload["profileId"]
        .as_str()
        .ok_or_else(|| "missing profileId in pending change".to_string())?
        .to_string();
    let action = payload["action"]
        .as_str()
        .ok_or_else(|| "missing action in pending agent fs change".to_string())?;
    match action {
        "add" => {
            let path = payload["path"]
                .as_str()
                .ok_or_else(|| "missing path in pending agent fs change".to_string())?;
            let mode = payload["mode"]
                .as_str()
                .ok_or_else(|| "missing mode in pending agent fs change".to_string())?;
            let record = omtn_agent::validate_fs_grant_add(path, mode)?;
            // The payload path was already canonical when the user confirmed
            // it. If re-canonicalizing now yields something else (the path
            // was swapped, e.g. replaced by a symlink), the grant would land
            // on a directory nobody approved — refuse and ask again.
            if record.path != path {
                return Err(format!(
                    "grant path changed between confirmation and apply ({path} → {})",
                    record.path
                ));
            }
            apply_fs_grant_add(&profile_id, &record).await
        }
        "remove" => {
            let root_id = payload["root_id"]
                .as_str()
                .ok_or_else(|| "missing root_id in pending agent fs change".to_string())?;
            if !omtn_agent::valid_fs_root_id(root_id) {
                return Err(format!("invalid agent fs root id: {root_id:?}"));
            }
            apply_fs_grant_remove(&profile_id, root_id).await
        }
        other => Err(format!("unknown agent fs change action: {other}")),
    }
}

/// Apply an approved MCP registry change — called from
/// `native_confirm_resolve` under kind "agent-mcp-server". The entry is
/// re-validated, which recomputes the command sha256 the registration pins.
#[cfg(feature = "agent-mcp")]
pub async fn apply_confirmed_mcp_change(payload: &serde_json::Value) -> Result<(), String> {
    let profile_id = payload["profileId"]
        .as_str()
        .ok_or_else(|| "missing profileId in pending change".to_string())?
        .to_string();
    let action = payload["action"]
        .as_str()
        .ok_or_else(|| "missing action in pending agent mcp change".to_string())?;
    let name = payload["name"]
        .as_str()
        .ok_or_else(|| "missing name in pending agent mcp change".to_string())?;
    match action {
        "add" => {
            let command = payload["command"]
                .as_str()
                .ok_or_else(|| "missing command in pending agent mcp change".to_string())?;
            let args: Vec<String> = payload["args"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let env: std::collections::BTreeMap<String, String> = payload["env"]
                .as_object()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|(key, value)| {
                            value.as_str().map(|value| (key.clone(), value.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let cwd = payload["cwd"].as_str();
            let entry =
                omtn_agent::mcp::validate_mcp_registry_add(name, command, &args, &env, cwd)?;
            apply_mcp_registry_add(&profile_id, &entry).await
        }
        "remove" => {
            if !omtn_agent::mcp::valid_mcp_name(name) {
                return Err(format!("invalid mcp server name: {name:?}"));
            }
            apply_mcp_registry_remove(&profile_id, name).await
        }
        other => Err(format!("unknown agent mcp change action: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_store_file_round_trips_with_private_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-secrets.json");
        let mut store = SecretStore::default();
        store.set(
            "k",
            AgentSecret {
                value: "v".to_string(),
                allowed_origins: vec!["https://a.test".to_string()],
            },
        );
        write_store_to(&path, &store).expect("write store");
        assert_eq!(read_store_from(&path).unwrap(), store);
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "secrets file must be user-only");
        }
        // Atomic write leaves no temp files behind.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers.len(), 1, "only the store file: {leftovers:?}");
        // A missing file reads as an empty store, never an error.
        let missing = dir.path().join("missing.json");
        assert_eq!(read_store_from(&missing).unwrap(), SecretStore::default());
    }

    #[test]
    fn secrets_file_is_a_sibling_of_desktop_json() {
        let secrets = secrets_path_for(crate::omtn_profiles::DEFAULT_PROFILE_ID)
            .expect("config dir");
        assert_eq!(secrets.file_name().unwrap(), "agent-secrets.json");
        assert_eq!(
            secrets.parent(),
            crate::config_root_dir().as_deref()
        );
    }

    /// Issue #18: a non-default profile's agent store lives under its own
    /// state directory, so secrets/grants/MCP registrations cannot cross
    /// profiles through the filesystem.
    #[test]
    fn agent_stores_are_per_profile() {
        let profile_id = "p_00112233445566778899aabbccddeeff";
        let expected = crate::config_root_dir().map(|d| d.join("profiles").join(profile_id));
        for path in [
            secrets_path_for(profile_id),
            fs_grants_path_for(profile_id),
            mcp_registry_path_for(profile_id),
        ] {
            let path = path.expect("config dir");
            assert_eq!(path.parent(), expected.as_deref());
        }
    }

    /// The rust-side equivalent of the web reflection test: the store gate
    /// is a registered sensitive-confirm kind (FIRST_SET behavior is pinned
    /// by the prepare-level test below). The P2/P4 kinds raise the same
    /// floor: fs grants and MCP registrations are registered kinds too.
    #[test]
    fn agent_sensitive_confirm_kinds_are_all_registered() {
        let kinds = omtn_confirm::SENSITIVE_CONFIRM_KINDS;
        assert!(kinds.contains(&SECRET_CONFIRM_KIND));
        assert!(kinds.contains(&FS_GRANT_CONFIRM_KIND), "floor: {kinds:?}");
        assert!(kinds.contains(&MCP_SERVER_CONFIRM_KIND), "floor: {kinds:?}");
        // The registered-kind floor: kinds only ever get added here.
        assert!(
            kinds.len() >= 8,
            "sensitive-confirm kinds must not silently shrink: {kinds:?}"
        );
    }

    /// End-to-end prepare behavior for the gate the commands rely on.
    #[test]
    fn first_set_and_change_demand_confirmation_but_identical_re_set_does_not() {
        let store = omtn_confirm::ConfirmStore::new();
        let request = || omtn_confirm::ConfirmRequest {
            kind: SECRET_CONFIRM_KIND.to_string(),
            title: "Store agent secret?".to_string(),
            message: "m".to_string(),
            fields: vec![],
        };
        let desc_a = omtn_agent::secret_descriptor("v1", &["https://a.test".to_string()]);
        let desc_b = omtn_agent::secret_descriptor("v2", &["https://a.test".to_string()]);
        // First set (existing=None) must confirm.
        store
            .prepare(None, &desc_a, request(), serde_json::json!({}))
            .expect("prepare")
            .expect("first agent secret store must require confirmation");
        // Change must confirm.
        store
            .prepare(Some(&desc_a), &desc_b, request(), serde_json::json!({}))
            .expect("prepare")
            .expect("changing a stored secret must require confirmation");
        // Identical re-set applies directly.
        assert_eq!(
            store.prepare(Some(&desc_a), &desc_a, request(), serde_json::json!({})),
            Ok(None)
        );
    }

    /// Same gate behavior for the P2/P4 kinds: a FIRST grant / registration
    /// confirms (a silently-exposed directory or spawnable command is
    /// exactly the "spendable against nothing anybody confirmed" case), any
    /// change confirms, an identical re-add applies directly.
    #[cfg(feature = "agent-mcp")]
    #[test]
    fn fs_and_mcp_first_sets_and_changes_demand_confirmation() {
        let store = omtn_confirm::ConfirmStore::new();
        let fs_request = || omtn_confirm::ConfirmRequest {
            kind: FS_GRANT_CONFIRM_KIND.to_string(),
            title: "Grant agent fs access?".to_string(),
            message: "m".to_string(),
            fields: vec![],
        };
        let desc_read = omtn_agent::fs_grant_descriptor("/tmp/ws", omtn_agent::FsGrantMode::Read);
        let desc_rw =
            omtn_agent::fs_grant_descriptor("/tmp/ws", omtn_agent::FsGrantMode::ReadWrite);
        store
            .prepare(None, &desc_read, fs_request(), serde_json::json!({}))
            .expect("prepare")
            .expect("first fs grant must require confirmation");
        store
            .prepare(
                Some(&desc_read),
                &desc_rw,
                fs_request(),
                serde_json::json!({}),
            )
            .expect("prepare")
            .expect("changing a grant (mode flip) must require confirmation");
        assert_eq!(
            store.prepare(
                Some(&desc_rw),
                &desc_rw,
                fs_request(),
                serde_json::json!({})
            ),
            Ok(None)
        );

        let mcp_request = || omtn_confirm::ConfirmRequest {
            kind: MCP_SERVER_CONFIRM_KIND.to_string(),
            title: "Register MCP server?".to_string(),
            message: "m".to_string(),
            fields: vec![],
        };
        let env: std::collections::BTreeMap<String, String> = Default::default();
        let entry_a = omtn_agent::mcp::validate_mcp_registry_add(
            "srv",
            &omtn_agent::mcp::test_path("mcp"),
            &["--stdio".to_string()],
            &env,
            None,
        )
        .unwrap();
        let entry_b = omtn_agent::mcp::validate_mcp_registry_add(
            "srv",
            &omtn_agent::mcp::test_path("mcp-v2"),
            &["--stdio".to_string()],
            &env,
            None,
        )
        .unwrap();
        let desc_a = omtn_agent::mcp::mcp_server_descriptor(&entry_a);
        let desc_b = omtn_agent::mcp::mcp_server_descriptor(&entry_b);
        store
            .prepare(None, &desc_a, mcp_request(), serde_json::json!({}))
            .expect("prepare")
            .expect("first mcp registration must require confirmation");
        store
            .prepare(Some(&desc_a), &desc_b, mcp_request(), serde_json::json!({}))
            .expect("prepare")
            .expect("changing a registration must require confirmation");
        assert_eq!(
            store.prepare(Some(&desc_b), &desc_b, mcp_request(), serde_json::json!({})),
            Ok(None)
        );
    }

    /// issue #16 W8-08: the confirmation view must show everything the
    /// registration pins. `cwd` changes how the registered command resolves
    /// relative paths and is part of the descriptor, so a changed cwd asks
    /// again — it has to be visible what is being confirmed.
    ///
    /// The entries are built directly: this is the pure view, and hardcoded
    /// Unix paths would not pass `validate_mcp_registry_add` on Windows
    /// (codex P3 review ④). What is pinned is the cwd row and the change
    /// row, plus which rows exist — not their exact order.
    #[cfg(feature = "agent-mcp")]
    #[test]
    fn mcp_confirmation_lists_cwd_next_to_command_args_and_env() {
        use omtn_agent::mcp::McpServerEntry;
        let entry = |args: &[&str], env: &[(&str, &str)], cwd: Option<&str>| McpServerEntry {
            name: "srv".to_string(),
            command: "/usr/local/bin/mcp".to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            cwd: cwd.map(str::to_string),
            command_sha256: String::new(),
        };
        fn row<'a>(fields: &'a [omtn_confirm::ConfirmField], label: &str) -> &'a omtn_confirm::ConfirmField {
            fields
                .iter()
                .find(|f| f.label == label)
                .unwrap_or_else(|| panic!("no {label} row"))
        }

        let with_cwd = mcp_confirm_fields(&entry(&["--stdio"], &[("ROOT", "/srv")], Some("/srv/app")), false);
        let mut labels: Vec<&str> = with_cwd.iter().map(|f| f.label.as_str()).collect();
        labels.sort_unstable();
        assert_eq!(
            labels,
            ["nc_mcp_args", "nc_mcp_change", "nc_mcp_command", "nc_mcp_cwd", "nc_mcp_env", "nc_mcp_name"]
        );
        // name / command are shown as the user entered them; args / env one
        // quoted element each, so boundaries and empty elements are visible
        // (review round 3 ②).
        assert_eq!(row(&with_cwd, "nc_mcp_name").value, "srv");
        assert_eq!(row(&with_cwd, "nc_mcp_command").value, "/usr/local/bin/mcp");
        assert_eq!(row(&with_cwd, "nc_mcp_args").value, r#"["--stdio"]"#);
        assert_eq!(row(&with_cwd, "nc_mcp_env").value, r#"{"ROOT":"/srv"}"#);
        let spaced = mcp_confirm_fields(&entry(&["a", "b c", ""], &[("ROOT", "/srv"), ("TOKEN", "x y")], None), false);
        assert_eq!(row(&spaced, "nc_mcp_args").value, r#"["a","b c",""]"#);
        assert_eq!(row(&spaced, "nc_mcp_env").value, r#"{"ROOT":"/srv","TOKEN":"x y"}"#);
        for label in ["nc_mcp_args", "nc_mcp_env"] {
            assert!(!row(&spaced, label).value_is_key, "{label} is literal data");
        }
        let cwd = row(&with_cwd, "nc_mcp_cwd");
        assert_eq!(cwd.value, "/srv/app");
        assert!(!cwd.value_is_key, "a user-supplied cwd is literal data");
        let change = row(&with_cwd, "nc_mcp_change");
        assert_eq!(change.value, "nc_mcp_change_new");
        assert!(change.value_is_key);

        // Without a cwd the row says "(none)" as a dictionary key, and a
        // re-registration reads as a replacement.
        let no_cwd = mcp_confirm_fields(&entry(&[], &[], None), true);
        let cwd = row(&no_cwd, "nc_mcp_cwd");
        assert_eq!((cwd.value.as_str(), cwd.value_is_key), ("nc_value_none", true));
        let change = row(&no_cwd, "nc_mcp_change");
        assert_eq!(change.value, "nc_mcp_change_replace");
        assert!(change.value_is_key);
        // Empty args and env read as "(none)" too.
        assert!(row(&no_cwd, "nc_mcp_args").value_is_key);
        assert!(row(&no_cwd, "nc_mcp_env").value_is_key);

        // A cwd that merely contains a dictionary key's text stays literal
        // (`value_is_key` is opt-in per field, never inferred from the value).
        let keyish = mcp_confirm_fields(&entry(&[], &[], Some("/opt/nc_value_none")), false);
        let cwd = row(&keyish, "nc_mcp_cwd");
        assert_eq!((cwd.value.as_str(), cwd.value_is_key), ("/opt/nc_value_none", false));
    }

    #[cfg(feature = "agent-mcp")]
    #[test]
    fn fs_grants_and_mcp_registry_files_round_trip_with_private_mode() {
        let dir = tempfile::tempdir().unwrap();

        let grants_path = dir.path().join("agent-fs-grants.json");
        let mut grants = omtn_agent::FsGrantStore::default();
        grants.set(
            "abcd1234",
            omtn_agent::FsGrant {
                path: "/tmp/ws".to_string(),
                mode: omtn_agent::FsGrantMode::ReadWrite,
            },
        );
        write_bytes_0600(&grants_path, &grants.to_json_bytes().unwrap()).expect("write grants");
        assert_eq!(read_grants_from(&grants_path).unwrap(), grants);

        let registry_path = dir.path().join("agent-mcp-registry.json");
        let env: std::collections::BTreeMap<String, String> = Default::default();
        let mut registry = omtn_agent::mcp::McpRegistry::default();
        registry.set(
            omtn_agent::mcp::validate_mcp_registry_add(
                "srv",
                &omtn_agent::mcp::test_path("mcp"),
                &[],
                &env,
                None,
            )
            .unwrap(),
        );
        write_bytes_0600(&registry_path, &registry.to_json_bytes().unwrap())
            .expect("write registry");
        assert_eq!(read_registry_from(&registry_path).unwrap(), registry);

        // Missing files read as empty stores, never errors.
        assert_eq!(
            read_grants_from(&dir.path().join("missing.json")).unwrap(),
            omtn_agent::FsGrantStore::default()
        );
        assert_eq!(
            read_registry_from(&dir.path().join("missing.json")).unwrap(),
            omtn_agent::mcp::McpRegistry::default()
        );

        #[cfg(unix)]
        for path in [&grants_path, &registry_path] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} must be user-only", path.display());
        }
        // Atomic writes leave no temp files behind.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            leftovers.len(),
            2,
            "only the two store files: {leftovers:?}"
        );
    }

    /// The registry is a config-dir sibling of the secret/grant files — it
    /// must never live in workspace-reachable storage (§5.3).
    #[test]
    fn agent_store_files_are_siblings_of_desktop_json() {
        let expected_parent = crate::config_root_dir();
        let expected_parent = expected_parent.as_deref();
        for (path, name) in [
            (
                fs_grants_path_for(crate::omtn_profiles::DEFAULT_PROFILE_ID),
                "agent-fs-grants.json",
            ),
            (
                mcp_registry_path_for(crate::omtn_profiles::DEFAULT_PROFILE_ID),
                "agent-mcp-registry.json",
            ),
        ] {
            let path = path.expect("config dir");
            assert_eq!(path.file_name().unwrap(), name);
            assert_eq!(path.parent(), expected_parent);
        }
    }

    /// The confirmed-change apply paths re-validate their payloads — a
    /// hand-forged pending payload cannot grant a non-directory or register
    /// a relative command.
    #[tokio::test]
    async fn confirmed_change_apply_paths_revalidate_payloads() {
        let missing = serde_json::json!({
            "action": "add",
            "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
            "path": "/nonexistent/omt-agent-test-dir",
            "mode": "read",
        });
        let err = apply_confirmed_fs_change(&missing)
            .await
            .expect_err("nonexistent grant path must be re-validated");
        assert!(err.contains("cannot be resolved"), "{err}");

        #[cfg(feature = "agent-mcp")]
        {
            let relative = serde_json::json!({
                "action": "add",
                "profileId": crate::omtn_profiles::DEFAULT_PROFILE_ID,
                "name": "srv",
                "command": "mcp-server",
                "args": [],
                "env": {},
                "cwd": null,
            });
            let err = apply_confirmed_mcp_change(&relative)
                .await
                .expect_err("relative command must be re-validated");
            assert!(err.contains("absolute path"), "{err}");
        }

        let unknown = serde_json::json!({"action": "explode"});
        assert!(apply_confirmed_fs_change(&unknown).await.is_err());
        #[cfg(feature = "agent-mcp")]
        assert!(apply_confirmed_mcp_change(&unknown).await.is_err());
    }
}
