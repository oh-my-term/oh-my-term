//! SSH install channel — tauri command surface (gitea oh-my-term#5).
//!
//! Layering:
//! - `client` / `engine` / `known_hosts` / `script` — tauri-free libraries;
//! - this module — commands, the native confirm / credential-window glue
//!   and the task registry.
//!
//! Security shape (issue #5):
//! - the SSH capability is its own permission (`allow-ssh-install`), granted
//!   only to the new-device wizard windows — it is NOT an extension of
//!   ws_proxy and never touches its origin pinning;
//! - host-key TOFU and install authorization go through the
//!   sensitive-confirm window with the full install context bound into the
//!   confirm payload;
//! - SSH passwords / private keys are collected by a NATIVE window
//!   (`native-ssh-creds.html`, app asset origin) — they never transit the
//!   omta page, IPC to the page, or page-visible storage;
//! - one install task at a time; every task has a cancel flag, an output
//!   cap and a single terminal state.

pub mod client;
#[cfg(test)]
mod e2e;
pub mod engine;
pub mod known_hosts;
pub mod script;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use engine::{EngineEvent, Hooks, InstallContext, PackageSource, PreflightReport, TargetPlatform};
use known_hosts::KnownHostsStore;
use serde_json::json;
use tauri::ipc::Channel;

use super::installer;
use super::omtn_confirm;
use tauri::Manager;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// One running/finished install task.
struct TaskEntry {
    /// Issue #18: status/cancel may only touch tasks of the caller's profile.
    profile_id: String,
    cancel: Arc<AtomicBool>,
    /// running | done | failed | cancelled | declined
    state: Mutex<String>,
    error: Mutex<Option<String>>,
    outcome: Mutex<Option<engine::InstallOutcome>>,
    preflight: Mutex<Option<PreflightReport>>,
    /// Last event for status polling without a Channel.
    last_event: Mutex<serde_json::Value>,
}

/// A pending native credential-window request.
struct CredRequestEntry {
    reply: tokio::sync::oneshot::Sender<client::HopCredentials>,
}

/// Cache key of one hop's credentials: the wizard session plus role/host/
/// port/username — never just `hop + username`, so two hops that happen to
/// share an address keep independent inputs.
#[derive(Hash, PartialEq, Eq, Clone)]
struct CredKey {
    is_jump: bool,
    host: String,
    port: u16,
    username: String,
}

impl CredKey {
    fn of(request: &engine::CredentialRequest) -> Self {
        CredKey {
            is_jump: request.is_jump,
            host: request.hop.host.clone(),
            port: request.hop.port,
            username: request.username.clone(),
        }
    }
}

/// One wizard session (v2 credential reuse): created implicitly by a probe
/// carrying a `sessionId`, matched by the run with the SAME id and
/// connection params, torn down on a successful or cancelled run, wizard close
/// (`ssh_install_forget`), owner-window destruction, or the 10-minute idle
/// sweep. Credentials only ever land here AFTER the server accepted them
/// (`credentials_accepted`); a rejection drops the cached copy at once.
struct WizardSession {
    /// Stable serialization of the connection params — probe and run must
    /// agree or the run refuses the session.
    params_key: String,
    /// Owning webview label — window destruction clears the session.
    owner_label: String,
    creds: HashMap<CredKey, client::HopCredentials>,
    /// The latest successful probe report (detected platform etc.).
    report: serde_json::Value,
    last_used: std::time::Instant,
    /// Cancel flag shared with the in-flight probe/run engine operation —
    /// ending the session stops it instead of leaving it parked.
    cancel: Arc<AtomicBool>,
    /// The native credential-window request this session currently waits
    /// on (if any) — dropped by [`SshInstallState::end_session`].
    pending_request: Option<String>,
}

/// Sessions idle longer than this are swept (a wizard left open unattended
/// must not keep credentials alive indefinitely).
const SESSION_IDLE: std::time::Duration = std::time::Duration::from_secs(600);

#[derive(Default)]
pub struct SshInstallState {
    tasks: Mutex<HashMap<String, TaskEntry>>,
    cred_requests: Mutex<HashMap<String, CredRequestEntry>>,
    sessions: Mutex<HashMap<String, WizardSession>>,
    /// Single-flight across probe AND run: they share the one native
    /// credential window and the one ACTIVE_CRED_REQUEST slot, so a second
    /// interaction must be refused, not overlap (codex review P1).
    interaction_in_flight: Mutex<bool>,
    /// Per-profile live known-hosts stores (issue #18). Every probe used to
    /// load its own snapshot from disk and save it back, so two concurrent
    /// first contacts silently dropped each other's pins (codex review P2);
    /// the map keeps that single-writer property while keeping trust anchors
    /// from crossing profiles.
    known_hosts: Mutex<HashMap<String, Arc<Mutex<KnownHostsStore>>>>,
}

impl SshInstallState {
    /// Claim the single interaction slot. Err when another probe/run (or
    /// an install task) still holds it.
    fn claim_interaction(&self) -> Result<(), String> {
        let mut slot = self.interaction_in_flight.lock().unwrap();
        if *slot {
            Err("another SSH probe or install is already running — wait for it to finish".into())
        } else {
            *slot = true;
            Ok(())
        }
    }

    /// Releases the interaction slot on drop. A probe holds it for its
    /// whole await; a RUN hands the release over to its spawned task via
    /// [`std::mem::forget`] on the guard right before spawning.
    fn interaction_guard(&self) -> impl Drop + '_ {
        struct SlotGuard<'a>(&'a SshInstallState);
        impl Drop for SlotGuard<'_> {
            fn drop(&mut self) {
                *self.0.interaction_in_flight.lock().unwrap() = false;
            }
        }
        SlotGuard(self)
    }

    /// THE session teardown path (forget / window destroyed / successful or
    /// cancelled run / idle sweep): cancel the in-flight engine operation,
    /// deny a pending credential window, drop the cached credentials.
    fn end_session(&self, session_id: &str) {
        let removed = self.sessions.lock().unwrap().remove(session_id);
        if let Some(session) = removed {
            session.cancel.store(true, Ordering::Relaxed);
            if let Some(request_id) = session.pending_request {
                self.cred_requests.lock().unwrap().remove(&request_id);
                // drop sender → the parked collect sees "window closed"
                let mut active = ACTIVE_CRED_REQUEST.lock().unwrap();
                if active.as_deref() == Some(request_id.as_str()) {
                    *active = None;
                }
            }
        }
    }

    /// Refresh a session's idle clock (a failed run keeps it for retry).
    fn touch_session(&self, session_id: &str) {
        if let Some(session) = self.sessions.lock().unwrap().get_mut(session_id) {
            session.last_used = std::time::Instant::now();
        }
    }

    /// Drop sessions that have been idle past [`SESSION_IDLE`]. Called from
    /// the periodic sweeper — never from a request path that holds the lock.
    pub fn sweep_idle_sessions(&self) {
        let expired: Vec<String> = {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .iter()
                .filter(|(_, s)| s.last_used.elapsed() >= SESSION_IDLE)
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in expired {
            self.end_session(&id);
        }
    }

    /// Drop every session owned by a webview label (window destroyed).
    pub fn forget_sessions_of_window(&self, label: &str) {
        let doomed: Vec<String> = {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .iter()
                .filter(|(_, s)| s.owner_label == label)
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in doomed {
            self.end_session(&id);
        }
    }
}

impl SshInstallState {
    fn shared_known_hosts(&self, profile_id: &str) -> Result<Arc<Mutex<KnownHostsStore>>, String> {
        let mut stores = self.known_hosts.lock().unwrap();
        if let Some(store) = stores.get(profile_id) {
            return Ok(store.clone());
        }
        let store = Arc::new(Mutex::new(known_hosts_store_for(profile_id)?));
        stores.insert(profile_id.to_string(), store.clone());
        Ok(store)
    }
}

impl SshInstallState {
    fn task_snapshot(&self, task_id: &str) -> Option<serde_json::Value> {
        let tasks = self.tasks.lock().unwrap();
        let t = tasks.get(task_id)?;
        Some(serde_json::json!({
            "taskId": task_id,
            "state": *t.state.lock().unwrap(),
            "error": t.error.lock().unwrap().clone(),
            "outcome": t.outcome.lock().unwrap().clone(),
            "preflight": t.preflight.lock().unwrap().clone(),
            "lastEvent": t.last_event.lock().unwrap().clone(),
        }))
    }
}

/// The profile's known-hosts store (sibling of its desktop.json).
fn known_hosts_path_for(profile_id: &str) -> Result<PathBuf, String> {
    crate::profile_state_dir(profile_id)
        .map(|dir| dir.join("ssh-known-hosts.json"))
        .ok_or_else(|| "cannot determine the config directory".to_string())
}

fn known_hosts_store_for(profile_id: &str) -> Result<KnownHostsStore, String> {
    KnownHostsStore::load(&known_hosts_path_for(profile_id)?)
}

/// Wizard session ids are page-chosen; the map key carries the profile so one
/// profile's probe can never inherit another profile's cached credentials or
/// report, and cannot evict the other's in-flight session.
fn scoped_session_id(profile_id: &str, session_id: &str) -> String {
    format!("{profile_id}\u{0}{session_id}")
}

// ---------------------------------------------------------------------------
// Desktop hooks: confirm windows + native credential window + Channel events
// ---------------------------------------------------------------------------

mod hooks;
use hooks::DesktopHooks;

fn field(label_key: &str, value: String) -> omtn_confirm::ConfirmField {
    omtn_confirm::ConfirmField {
        label: label_key.to_string(),
        value,
        value_is_key: false,
    }
}

/// A confirm row whose value is an i18n key (translated by the confirm page)
/// — for fixed warning / status copy, never for page-supplied data.
fn key_field(label_key: &str, value_key: &str) -> omtn_confirm::ConfirmField {
    omtn_confirm::ConfirmField {
        label: label_key.to_string(),
        value: value_key.to_string(),
        value_is_key: true,
    }
}

/// The confirm content for one install authorization (issue #16 W5-01/02).
pub(crate) struct InstallAuthorizeConfirm {
    pub kind: &'static str,
    pub title_key: &'static str,
    pub message_key: &'static str,
    pub fields: Vec<omtn_confirm::ConfirmField>,
    pub payload: serde_json::Value,
}

/// issue #16 W5-01 / W5-02: what the install-authorization confirm shows.
/// Pure — the hook decides `own_key` from app state and only displays this.
///
/// - `insecure_server_tls` (W5-01) decides whether the target skips server
///   certificate verification during registration, so it is part of what the
///   user authorizes: when set, the title / message switch to an explicit
///   warning variant, a confirm row spells it out, and the flag is bound into
///   the payload — never a silent difference between identical prompts.
/// - `own_key == false` (W5-02): the pubkey is NOT the app's global identity
///   key. The confirm shows the full line plus its standard OpenSSH
///   fingerprint either way; any other key gets its own kind and wording that
///   says whoever holds the private key gets SSH access to the target.
pub(crate) fn install_authorize_request(
    ctx: &InstallContext,
    own_key: bool,
) -> InstallAuthorizeConfirm {
    let pubkey = ctx.authorized_pubkey.trim();
    // Standard OpenSSH fingerprint of the KEY (comment excluded) — the same
    // value `ssh-keygen -lf` and the Settings page print. "?" is unreachable
    // defense: plan intake already refused lines that do not parse
    // (`script::validate_authorized_pubkey` in ssh_install_run).
    let fingerprint = super::identity::parse_pubkey_material(pubkey)
        .map(|k| k.fingerprint(ssh_key::HashAlg::Sha256).to_string())
        .unwrap_or_else(|| "?".to_string());
    // Kinds are string literals by convention: the same spelling must appear
    // in omtn-confirm::SENSITIVE_CONFIRM_KINDS and in the desktop resolver.
    let transport = if ctx.plain_http_server {
        ServerTransport::PlainHttp
    } else if ctx.insecure_server_tls {
        ServerTransport::TlsOff
    } else {
        ServerTransport::Secure
    };
    let (kind, title_key, message_key) = match (own_key, transport) {
        (true, ServerTransport::Secure) => (
            "ssh-install-authorize",
            "ssh_confirm_authorize_title",
            "ssh_confirm_authorize_message",
        ),
        (true, ServerTransport::TlsOff) => (
            "ssh-install-authorize",
            "ssh_confirm_authorize_title_insecure",
            "ssh_confirm_authorize_message_insecure",
        ),
        (true, ServerTransport::PlainHttp) => (
            "ssh-install-authorize",
            "ssh_confirm_authorize_title_plain_http",
            "ssh_confirm_authorize_message_plain_http",
        ),
        (false, ServerTransport::Secure) => (
            "ssh-install-authorize-foreign-key",
            "ssh_confirm_authorize_title_foreign_key",
            "ssh_confirm_authorize_message_foreign_key",
        ),
        (false, ServerTransport::TlsOff) => (
            "ssh-install-authorize-foreign-key",
            "ssh_confirm_authorize_title_foreign_key_insecure",
            "ssh_confirm_authorize_message_foreign_key_insecure",
        ),
        (false, ServerTransport::PlainHttp) => (
            "ssh-install-authorize-foreign-key",
            "ssh_confirm_authorize_title_foreign_key_plain_http",
            "ssh_confirm_authorize_message_foreign_key_plain_http",
        ),
    };
    let mut fields = vec![
        field("ssh_field_target", format!("{}:{}", ctx.target.host, ctx.target.port)),
        field("ssh_field_user", ctx.username.clone()),
        field(
            "ssh_field_via",
            ctx.jump
                .as_ref()
                .map(|j| format!("{}:{}", j.host, j.port))
                .unwrap_or_else(|| "direct".to_string()),
        ),
        field("ssh_field_hostkey", format!("SHA256:{}", ctx.target_fingerprint_b64)),
        field("ssh_field_server", ctx.server_url.clone()),
    ];
    // Exactly one transport row, chosen by the same `transport` the title
    // and message used: plain http with "skip certificate verification"
    // ticked is one situation, not two (codex round 3).
    match transport {
        ServerTransport::Secure => {}
        ServerTransport::TlsOff => fields.push(key_field("ssh_field_tls_verify", "ssh_tls_verify_off")),
        ServerTransport::PlainHttp => {
            fields.push(key_field("ssh_field_tls_verify", "ssh_tls_plain_http"))
        }
    }
    // The page-supplied line renders as DATA (never translated) and in full:
    // this is byte-for-byte what lands in authorized_keys.
    fields.push(field("ssh_field_pubkey", pubkey.to_string()));
    fields.push(field("ssh_field_pubkey_fp", fingerprint));
    fields.push(key_field(
        "ssh_field_pubkey_owner",
        if own_key {
            "ssh_pubkey_owner_own"
        } else {
            "ssh_pubkey_owner_foreign"
        },
    ));
    fields.push(field(
        "ssh_field_package",
        format!("{} ({})", ctx.pkg_name, &ctx.pkg_sha256[..12.min(ctx.pkg_sha256.len())]),
    ));
    fields.push(field(
        "ssh_field_resume",
        if ctx.resume { "yes" } else { "no" }.to_string(),
    ));
    InstallAuthorizeConfirm {
        kind,
        title_key,
        message_key,
        fields,
        payload: json!({
            "target": format!("{}:{}", ctx.target.host, ctx.target.port),
            "sha256": ctx.pkg_sha256,
            "authorizedPubkey": pubkey,
            "ownKey": own_key,
            "insecureServerTls": ctx.insecure_server_tls,
            "plainHttpServer": ctx.plain_http_server,
        }),
    }
}

/// How the registration step reaches the omts server — decides the warning
/// copy of the install confirm (issue #16 W5-01 / codex round 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerTransport {
    Secure,
    /// https with certificate verification switched off.
    TlsOff,
    /// plain `http://` — no TLS at all.
    PlainHttp,
}

/// issue #16 (codex round 2): the install plan's server address under the
/// SAME policy as the app's own server root
/// ([`crate::shell_config::normalize_web_base_url`]): https only in a
/// release build, http for loopback hosts only in a debug build. The setup
/// token is sent to this address; on any other `http://` host that would be
/// a credential in clear text on the network, so the plan is refused here,
/// before any connection.
fn plan_server_url(raw: &str, allow_dev_http: bool) -> Result<String, String> {
    crate::shell_config::normalize_web_base_url(raw, allow_dev_http)
        .map(|url| url.trim_end_matches('/').to_string())
        .map_err(|e| format!("server_url_not_allowed: {e}"))
}

/// Open the native credential window and await its submit/cancel.
/// `pending_note` links the request to its wizard session so ending the
/// session denies a window that would otherwise park for the full 600 s.
async fn collect_credentials_via_window(
    app: &tauri::AppHandle,
    request: &engine::CredentialRequest,
    pending_note: Option<(&SshInstallState, &str)>,
    retry: bool,
) -> Result<client::HopCredentials, String> {
    let state = app.state::<SshInstallState>();
    let request_id = {
        use rand_core::RngCore;
        let mut b = [0u8; 16];
        rand_core::OsRng.fill_bytes(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    state
        .cred_requests
        .lock()
        .unwrap()
        .insert(request_id.clone(), CredRequestEntry { reply: tx });
    ACTIVE_CRED_REQUEST
        .lock()
        .unwrap()
        .replace(request_id.clone());
    if let Some((session_state, sid)) = pending_note {
        if let Some(session) = session_state.sessions.lock().unwrap().get_mut(sid) {
            session.pending_request = Some(request_id.clone());
        }
    }

    open_creds_window(app, &request_id, request, retry)?;

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(600), rx).await;
    if let Some((session_state, sid)) = pending_note {
        if let Some(session) = session_state.sessions.lock().unwrap().get_mut(sid) {
            if session.pending_request.as_deref() == Some(request_id.as_str()) {
                session.pending_request = None;
            }
        }
    }
    match outcome {
        Ok(Ok(creds)) => Ok(creds),
        Ok(Err(_)) => Err("credential window closed".to_string()),
        Err(_) => {
            let _ = state.cred_requests.lock().unwrap().remove(&request_id);
            let _ = close_creds_window(app);
            Err("credential entry timed out".to_string())
        }
    }
}

static ACTIVE_CRED_REQUEST: Mutex<Option<String>> = Mutex::new(None);

fn open_creds_window(
    app: &tauri::AppHandle,
    request_id: &str,
    request: &engine::CredentialRequest,
    retry: bool,
) -> Result<(), String> {
    // Both paths carry the FULL hop context: a reused window navigating
    // with only the id would show the previous hop's label (codex P1).
    // `retry` reopens the window after a server rejection — the page then
    // leads with WHY it is back (gitea #9).
    let query = format!(
        "native-ssh-creds.html?id={request_id}&host={}&port={}&user={}&jump={}&retry={}",
        url_encode(&request.hop.host),
        request.hop.port,
        url_encode(&request.username),
        request.is_jump as u8,
        retry as u8
    );
    let (native_theme, bg_color) = crate::initial_window_theme_and_bg();
    let theme_name = crate::initial_theme_name();
    if let Some(existing) = app.get_webview_window("ssh-creds") {
        let _ = existing.set_background_color(Some(bg_color));
        let _ = existing.set_theme(Some(native_theme));
        let _ = existing.eval(format!(
            "try{{localStorage.setItem('theme',{});}}catch(_){{}}location.replace('{}')",
            serde_json::json!(theme_name),
            query.replace('\'', "%27")
        ));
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
        "ssh-creds",
        tauri::WebviewUrl::App(query.into()),
    )
    .title("SSH credentials — Oh My Term")
    .background_color(bg_color)
    .theme(Some(native_theme))
    .visible(false)
    .initialization_script(theme_init)
    .disable_drag_drop_handler()
    .inner_size(520.0, 520.0)
    .resizable(false)
    .minimizable(false)
    .always_on_top(true)
    .on_page_load(|window, payload| {
        if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
            let _ = window.show();
            let _ = window.set_focus();
        }
    })
    .on_navigation(|nav_url| {
        if !crate::allows_local_app_navigation(nav_url) {
            tracing::warn!("ssh-creds blocked navigation to: {nav_url}");
            return false;
        }
        true
    });
    // Dedicated store (issue #18 review P1-7): the credential page must not
    // share the default business profile's WebView storage.
    wb = wb.data_directory(crate::native_surface_data_dir(app, "_ssh-creds")?);
    #[cfg(target_os = "macos")]
    {
        wb = wb.data_store_identifier(crate::profile_data_store_identifier("_ssh-creds"));
    }
    let proxy_args = crate::proxy_config::webview_browser_args();
    let window = if proxy_args.is_empty() {
        wb.build()
    } else {
        wb.additional_browser_args(&proxy_args).build()
    }
    .map_err(|e| e.to_string())?;
    crate::schedule_popup_reveal_fallback(window);
    Ok(())
}

fn close_creds_window(app: &tauri::AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("ssh-creds") {
        let _ = w.close();
    }
    Ok(())
}

fn url_encode(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '@') {
                c.to_string()
            } else {
                format!("%{:02x}", c as u32)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn parse_endpoint(v: &serde_json::Value, default_port: u16) -> Result<client::Endpoint, String> {
    let host = v
        .get("host")
        .and_then(|h| h.as_str())
        .filter(|h| !h.trim().is_empty() && h.len() <= 255)
        .ok_or("host must be a non-empty string")?;
    // Hostnames/IPs only: no scheme, no userinfo, no path smuggled in.
    if host.contains("://") || host.contains('/') || host.contains('@') {
        return Err("host must be a bare hostname or IP".into());
    }
    let port = match v.get("port") {
        None => default_port,
        Some(p) => p
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .ok_or("port must be 1-65535")? as u16,
    };
    Ok(client::Endpoint {
        host: host.trim().to_string(),
        port,
    })
}

fn parse_topology(v: &serde_json::Value) -> Result<client::Topology, String> {
    let jump = match v.get("jump") {
        None | Some(serde_json::Value::Null) => None,
        Some(j) => Some(parse_endpoint(j, 22)?),
    };
    let proxy_url = match v.get("proxyUrl") {
        None | Some(serde_json::Value::Null) => None,
        Some(p) => {
            let raw = p
                .as_str()
                .ok_or_else(|| "proxyUrl must be a string".to_string())?;
            if raw.is_empty() {
                None
            } else {
                Some(
                    omt_common::proxy_tunnels::ProxyUrl::parse(raw)
                        .map(|_| raw.to_string())
                        .ok_or_else(|| {
                            "proxyUrl must be socks5:// or http:// with a host".to_string()
                        })?,
                )
            }
        }
    };
    Ok(client::Topology { jump, proxy_url })
}

/// Connection fields shared by probe and run (all non-secret). Returns
/// target/username/jump/topology; `platform` handling differs by caller.
fn parse_connection_fields(
    v: &serde_json::Value,
) -> Result<(client::Endpoint, String, Option<String>, client::Topology), String> {
    let target = v
        .get("target")
        .ok_or_else(|| "target is required".to_string())
        .and_then(|t| parse_endpoint(t, 22))?;
    let username = v
        .get("username")
        .and_then(|u| u.as_str())
        .filter(|u| !u.trim().is_empty() && u.len() <= 64)
        .ok_or("username must be a non-empty string")?
        .trim()
        .to_string();
    // Usernames ride into remote commands in a few places — keep them to a
    // safe charset like device names.
    if !username
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_'))
    {
        return Err("username contains disallowed characters".into());
    }
    let topology = match v.get("topology") {
        None => client::Topology::default(),
        Some(t) => parse_topology(t)?,
    };
    let jump_username = match topology.jump {
        Some(_) => Some(
            v.get("jumpUsername")
                .and_then(|u| u.as_str())
                .filter(|u| !u.trim().is_empty() && u.len() <= 64)
                .ok_or("jumpUsername is required when a jump host is configured")?
                .trim()
                .to_string(),
        ),
        None => None,
    };
    Ok((target, username, jump_username, topology))
}

/// Fields the page may set on a probe (all non-secret). The v2 wizard
/// sends NO platform — detection fills it in. A legacy omta still sends
/// its user-picked platform; it becomes `expected_platform` so the v1
/// early mismatch error keeps working.
fn parse_probe_spec(v: &serde_json::Value) -> Result<engine::ProbeSpec, String> {
    let (target, username, jump_username, topology) = parse_connection_fields(v)?;
    let expected_platform = match v.get("platform").and_then(|p| p.as_str()) {
        None | Some("") => None,
        Some(p) => Some(TargetPlatform::from_str(p).ok_or("unsupported platform")?),
    };
    Ok(engine::ProbeSpec {
        target,
        username,
        jump_username,
        topology,
        expected_platform,
    })
}

/// The full install spec: connection fields + a REQUIRED platform (the
/// v2 wizard passes the probe's detected value; the engine re-verifies it
/// against a fresh detection on the run connection) + macOS autostart.
fn parse_install_spec(v: &serde_json::Value) -> Result<engine::InstallSpec, String> {
    let (target, username, jump_username, topology) = parse_connection_fields(v)?;
    let platform = TargetPlatform::from_str(
        v.get("platform")
            .and_then(|p| p.as_str())
            .ok_or("platform is required (the probe-detected value)")?,
    )
    .ok_or("unsupported platform")?;
    let macos_autostart = match v.get("macosAutostart").and_then(|m| m.as_str()) {
        None | Some("") => None,
        Some(m @ ("--user" | "--system")) => Some(m.to_string()),
        Some(_) => return Err("macosAutostart must be --user or --system".into()),
    };
    Ok(engine::InstallSpec {
        target,
        username,
        jump_username,
        topology,
        platform,
        macos_autostart,
        device_name: String::new(),
        server_url: String::new(),
        plain_http_server: false,
        setup_token: String::new(),
        insecure_server_tls: false,
        authorized_pubkey: String::new(),
        release_pubkey_b64: String::new(),
        release_host: None,
        package: PackageSource::LocalFile {
            path: PathBuf::new(),
            sha256: String::new(),
            pkg_name: String::new(),
            version: String::new(),
        },
    })
}

/// Stable fingerprint of a probe spec's connection params — the value the
/// session stores at probe time and the run must reproduce exactly.
fn probe_params_key(spec: &engine::ProbeSpec) -> String {
    serde_json::to_string(&serde_json::json!({
        "target": { "host": spec.target.host, "port": spec.target.port },
        "username": spec.username,
        "jumpUsername": spec.jump_username,
        "topology": {
            "jump": spec.topology.jump.as_ref().map(|j| { serde_json::json!({ "host": j.host, "port": j.port }) }),
            "proxyUrl": spec.topology.proxy_url,
        },
    }))
    .unwrap_or_default()
}

/// Probe = connect + TOFU + authenticate + detect platform + preflight.
/// No install, no authorization — the "test connection" button.
/// `session_id` (v2): minted by the page per wizard open; accepted
/// credentials stay cached inside it so the following run skips the
/// credential windows.
#[tauri::command]
pub async fn ssh_install_probe(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    spec: serde_json::Value,
    session_id: Option<String>,
    on_event: tauri::ipc::JavaScriptChannelId,
) -> Result<serde_json::Value, String> {
    let spec = parse_probe_spec(&spec)?;
    let profile_id = crate::require_profile_for_label(&app, webview.label())?.id;
    let params_key = probe_params_key(&spec);
    let state = app.state::<SshInstallState>();
    state.claim_interaction()?;
    // Probe holds the slot for its whole await — every return path below
    // flows through the drop of this guard.
    let _slot = state.interaction_guard();
    // The cancel flag lives IN the session for v2 (forget ends the
    // in-flight probe); legacy callers get an anonymous flag.
    let scoped_session = session_id
        .as_deref()
        .map(|sid| scoped_session_id(&profile_id, sid));
    let cancel = match &scoped_session {
        Some(sid) => {
            let label = webview.label().to_string();
            let mut sessions = state.sessions.lock().unwrap();
            match sessions.get_mut(sid) {
                Some(existing) if existing.params_key == params_key => {
                    // Same params: keep accepted credentials (repeat probe
                    // skips the windows) and the pending request link.
                    existing.owner_label = label;
                    existing.last_used = std::time::Instant::now();
                    existing.cancel.clone()
                }
                _ => {
                    // New session, or params drifted (the page normally
                    // forgets first — this is the native backstop): the
                    // cached credentials belong to the OLD connection
                    // params and MUST NOT survive into this one.
                    if let Some(old) = sessions.remove(sid) {
                        old.cancel.store(true, Ordering::Relaxed);
                        if let Some(request_id) = old.pending_request {
                            state.cred_requests.lock().unwrap().remove(&request_id);
                        }
                    }
                    let cancel = Arc::new(AtomicBool::new(false));
                    sessions.insert(
                        sid.clone(),
                        WizardSession {
                            params_key: params_key.clone(),
                            owner_label: label,
                            creds: HashMap::new(),
                            report: serde_json::Value::Null,
                            last_used: std::time::Instant::now(),
                            cancel: cancel.clone(),
                            pending_request: None,
                        },
                    );
                    cancel
                }
            }
        }
        None => Arc::new(AtomicBool::new(false)),
    };
    let hooks = Arc::new(DesktopHooks {
        app: app.clone(),
        channel: on_event.channel_on(webview),
        cancel,
        session: scoped_session.clone(),
        params_key,
        pending: Mutex::new(HashMap::new()),
        rejected: Mutex::new(std::collections::HashSet::new()),
        allow_default_keys: profile_id == crate::omtn_profiles::DEFAULT_PROFILE_ID,
    });
    let hosts = state.shared_known_hosts(&profile_id)?;
    match engine::probe(&spec, &hooks, &hosts).await {
        Ok(report) => {
            let value = serde_json::to_value(&report).map_err(|e| e.to_string())?;
            if let Some(sid) = &scoped_session {
                let mut sessions = state.sessions.lock().unwrap();
                if let Some(session) = sessions.get_mut(sid) {
                    // Only publish into a session that still exists AND
                    // still matches this probe's params (a forget or a
                    // params change in between rebuilds the entry).
                    if session.params_key == hooks.params_key {
                        session.report = value.clone();
                        session.last_used = std::time::Instant::now();
                    }
                }
            }
            Ok(value)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Run the full install as a background task; returns the task id.
/// Progress flows through the Channel; `ssh_install_status` polls state.
/// `session_id` (v2): must reference a session this page created with a
/// successful probe and the SAME connection params — its cached
/// credentials are reused, and the session is torn down on success or
/// cancellation (a failed run keeps it so the page can retry without a
/// fresh probe).
#[tauri::command]
pub async fn ssh_install_run(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    installer_state: tauri::State<'_, installer::InstallerState>,
    spec: serde_json::Value,
    plan: serde_json::Value,
    session_id: Option<String>,
    on_event: tauri::ipc::JavaScriptChannelId,
) -> Result<String, String> {
    let state = app.state::<SshInstallState>();
    let profile_id = crate::require_profile_for_label(&app, webview.label())?.id;
    let mut spec = parse_install_spec(&spec)?;
    let params_key = probe_params_key(&spec.probe_spec());
    let scoped_session = session_id
        .as_deref()
        .map(|sid| scoped_session_id(&profile_id, sid));
    // v2: the session's cancel flag also stops the INSTALL (forget / window
    // destruction), not just the probe. No session id = legacy omta — the
    // v2 page itself refuses to call run without one (dialog.js snapshot
    // guard), so this anonymous-flag path only serves old callers.
    let cancel = match &scoped_session {
        Some(sid) => {
            let sessions = state.sessions.lock().unwrap();
            match sessions.get(sid) {
                Some(s) if s.params_key == params_key => s.cancel.clone(),
                Some(_) => {
                    return Err(
                        "the connection details changed since the probe — test the \
                         connection again"
                            .into(),
                    )
                }
                None => {
                    return Err("unknown SSH session — test the connection first".into());
                }
            }
        }
        None => Arc::new(AtomicBool::new(false)),
    };
    state.claim_interaction()?;
    let slot_guard = state.interaction_guard();

    // Plan fields (the secret-ish setup token and public binding values).
    // issue #16 (codex round 2): the server address follows the SAME policy
    // as the app's own server root — https only in a release build, loopback
    // http in a debug build — instead of accepting any `http://` host. The
    // setup token is sent to this address in clear on plain http.
    let server_url = plan_server_url(
        plan
            .get("serverUrl")
            .and_then(|s| s.as_str())
            .ok_or("serverUrl is required")?,
        cfg!(debug_assertions),
    )?;
    spec.plain_http_server = server_url.starts_with("http://");
    spec.server_url = server_url;
    spec.setup_token = plan
        .get("setupToken")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or("setupToken is required")?
        .to_string();
    spec.insecure_server_tls = plan
        .get("insecureServerTls")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    spec.authorized_pubkey = plan
        .get("authorizedPubkey")
        .and_then(|s| s.as_str())
        .ok_or("authorized_pubkey_invalid: is required")?
        .trim()
        .to_string();
    // Refuse a line that is not a real Ed25519 key HERE — before any
    // connection, confirm window or package upload (issue #16 codex round 1:
    // the template validation only used to catch it after the upload).
    script::validate_authorized_pubkey(&spec.authorized_pubkey)?;
    spec.device_name = plan
        .get("deviceName")
        .and_then(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or("device_name_invalid: is required")?
        .trim()
        .to_string();
    // `code: detail` — the page translates by the code (issue #16, codex
    // round 2).
    if !spec
        .device_name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_'))
    {
        return Err("device_name_invalid: only letters, digits and @ . - _ are allowed".into());
    }
    // Free text that the templates substitute: a slot marker inside it would
    // be rewritten by (or collide with) a later substitution.
    if spec.device_name.contains("@@") {
        return Err("device_name_invalid: must not contain '@@'".into());
    }

    // Package: resolved ONLY from a verified installer download id.
    let download_id = plan
        .get("downloadId")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or("downloadId is required — download the package in the installer first")?;
    let (path, sha256, artifact_key, metainfo_base, release_pin_b64) =
        installer::resolve_verified_download(&installer_state, download_id, webview.label())?;
    let version = version_from_artifact_key(&artifact_key)
        .ok_or("cannot parse the version from the artifact name")?;
    // Platform cross-check against the artifact itself.
    let artifact_platform = platform_from_artifact_key(&artifact_key);
    if artifact_platform != Some(spec.platform.as_str()) {
        return Err(format!(
            "the downloaded package is for {} but the wizard selected {}",
            artifact_platform.unwrap_or("an unknown platform"),
            spec.platform.as_str()
        ));
    }
    spec.package = PackageSource::VerifiedStaging {
        path,
        sha256,
        pkg_name: artifact_key,
        version,
    };

    // Release trust the target pins: the key that verified the metainfo
    // this package came from (captured on the download record — the user
    // may rotate the global pin between download and install) and the dist
    // base it came from.
    spec.release_pubkey_b64 = release_pin_b64;
    spec.release_host = Some(metainfo_base);

    let task_id = {
        use rand_core::RngCore;
        let mut b = [0u8; 8];
        rand_core::OsRng.fill_bytes(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
    };
    // Single-flight: the running-check AND the slot claim happen under one
    // lock — checking first and inserting ~90 lines later let two windows
    // both pass the check and start (codex review P2). The interaction
    // slot was claimed further up (probe shares it).
    {
        let mut tasks = state.tasks.lock().unwrap();
        let running = tasks
            .values()
            .any(|t| t.profile_id == profile_id && *t.state.lock().unwrap() == "running");
        if running {
            return Err("an SSH install is already running — cancel it first".into());
        }
        tasks.insert(
            task_id.clone(),
            TaskEntry {
                profile_id: profile_id.clone(),
                cancel: cancel.clone(),
                state: Mutex::new("running".to_string()),
                error: Mutex::new(None),
                outcome: Mutex::new(None),
                preflight: Mutex::new(None),
                last_event: Mutex::new(serde_json::Value::Null),
            },
        );
    }

    let app2 = app.clone();
    let task_id2 = task_id.clone();
    let channel = on_event.channel_on(webview);
    let hosts = state.shared_known_hosts(&profile_id)?;
    let task_session = scoped_session.clone();
    let task_params_key = params_key.clone();
    // From here the spawned task owns the interaction slot (it releases in
    // its terminal block). Forget the guard so an early Err above keeps
    // its automatic release but this success path does not double-free.
    std::mem::forget(slot_guard);
    tokio::spawn(async move {
        let hooks = Arc::new(DesktopHooks {
            app: app2.clone(),
            channel,
            cancel,
            session: task_session.clone(),
            params_key: task_params_key,
            pending: Mutex::new(HashMap::new()),
            rejected: Mutex::new(std::collections::HashSet::new()),
            allow_default_keys: profile_id == crate::omtn_profiles::DEFAULT_PROFILE_ID,
        });
        let result = engine::run_install(&spec, &hooks, &hosts).await;
        // The wizard finalizes on the done/failed channel events (same
        // stream as the stage lines) — built here, emitted AFTER the
        // teardown below so a done event can never arrive while the
        // session's credentials are still live (codex review P1 ordering).
        let final_event = match &result {
            Ok(outcome) => Some(engine::EngineEvent::Done(Box::new(outcome.clone()))),
            Err(engine::EngineError::Cancelled) => None,
            Err(e) => Some(engine::EngineEvent::Failed(e.to_string())),
        };
        let st = app2.state::<SshInstallState>();
        // Terminal state: release the interaction slot. Success/cancel tear
        // the wizard session down FIRST (cached credentials die here, a
        // pending credential window is denied, the cancel flag arms). A
        // FAILED run keeps the session alive: the page's Retry button
        // re-runs the install against the same probe and credentials — the
        // wizard close / idle sweep / window destruction still own the
        // credential lifetime.
        *st.interaction_in_flight.lock().unwrap() = false;
        let keep_session = matches!(
            &result,
            Err(e) if !matches!(e, engine::EngineError::Cancelled)
        );
        if let Some(sid) = &task_session {
            if keep_session {
                st.touch_session(sid);
            } else {
                st.end_session(sid);
            }
        }
        let mut tasks = st.tasks.lock().unwrap();
        if let Some(t) = tasks.get_mut(&task_id2) {
            match result {
                Ok(outcome) => {
                    *t.state.lock().unwrap() = "done".to_string();
                    *t.outcome.lock().unwrap() = Some(outcome);
                }
                Err(engine::EngineError::Cancelled) => {
                    *t.state.lock().unwrap() = "cancelled".to_string();
                }
                Err(engine::EngineError::Declined(m)) => {
                    *t.state.lock().unwrap() = "declined".to_string();
                    *t.error.lock().unwrap() = Some(m);
                }
                Err(e) => {
                    *t.state.lock().unwrap() = "failed".to_string();
                    *t.error.lock().unwrap() = Some(e.to_string());
                }
            }
        }
        if let Some(event) = final_event {
            hooks.emit(event);
        }
    });
    Ok(task_id)
}

fn version_from_artifact_key(key: &str) -> Option<String> {
    let stem = key.trim_end_matches(".gz").trim_end_matches(".exe");
    let idx = stem.rfind("-v")?;
    let v = &stem[idx + 2..];
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.') {
        Some(v.to_string())
    } else {
        None
    }
}

fn platform_from_artifact_key(key: &str) -> Option<&str> {
    for (prefix, platform) in [
        ("omtc-linux-amd64-", "linux/amd64"),
        ("omtc-linux-arm64-", "linux/arm64"),
        ("omtc-windows-amd64-", "windows/amd64"),
        ("omtc-windows-arm64-", "windows/arm64"),
        ("omtc-darwin-arm64-", "macos/arm64"),
    ] {
        if key.starts_with(prefix) {
            return Some(platform);
        }
    }
    None
}

/// Forget one wizard session (v2): drops its cached credentials and
/// report AND stops whatever the session still has in flight (in-flight
/// probe/install cancel flag + pending credential window). The page calls
/// this when the wizard closes or connection details change; the idle
/// sweep and window destruction route through the same end_session.
#[tauri::command]
pub fn ssh_install_forget(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    session_id: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    app.state::<SshInstallState>()
        .end_session(&scoped_session_id(&profile_id, &session_id));
    Ok(())
}

/// Pick a private-key file for the ACTIVE credential request (native
/// window only). Reads it with a hard cap and returns {name, content} for
/// the window's textarea — the key content still only ever lives in the
/// shell process and the native window, never in the omta page.
#[tauri::command]
pub async fn ssh_creds_pick_key(
    app: tauri::AppHandle,
    request_id: String,
) -> Result<Option<serde_json::Value>, String> {
    let request_live = |app: &tauri::AppHandle, id: &str| {
        app.state::<SshInstallState>()
            .cred_requests
            .lock()
            .unwrap()
            .contains_key(id)
    };
    if !request_live(&app, &request_id) {
        return Err("unknown credential request".into());
    }
    let app_pick = app.clone();
    let picked = tokio::task::spawn_blocking(move || {
        tauri_plugin_dialog::DialogExt::dialog(&app_pick)
            .file()
            .blocking_pick_file()
    })
    .await
    .map_err(|e| format!("dialog task failed: {e}"))?;
    let Some(picked) = picked else {
        return Ok(None);
    };
    let path = picked
        .as_path()
        .ok_or("unsupported file source")?
        .to_path_buf();
    // The dialog is modal-ish but slow: the request may have been
    // answered/cancelled meanwhile — never feed a dead request.
    if !request_live(&app, &request_id) {
        return Ok(None);
    }
    const KEY_MAX: u64 = 64 * 1024;
    let read = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
        use std::io::Read;
        let file =
            std::fs::File::open(&path).map_err(|e| format!("cannot open the key file: {e}"))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("cannot stat the key file: {e}"))?;
        // Regular files only — a metadata size of 0 says nothing about how
        // much a device/special file will actually yield (codex P1).
        if !meta.file_type().is_file() {
            return Err("not a regular file".into());
        }
        if meta.len() > KEY_MAX {
            return Err("the private key file must not exceed 64 KiB".into());
        }
        // Bounded read regardless: the file may have GROWN between the
        // stat and the read.
        let mut buf = Vec::new();
        file.take(KEY_MAX + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("cannot read the key file: {e}"))?;
        if buf.len() as u64 > KEY_MAX {
            return Err("the private key file must not exceed 64 KiB".into());
        }
        let content = String::from_utf8(buf)
            .map_err(|_| "the private key file is not valid UTF-8 text".to_string())?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        Ok((name, content))
    })
    .await
    .map_err(|e| format!("read task failed: {e}"))??;
    // The blocking read can outlive the request (user answered / window
    // reused meanwhile) — never feed a dead request.
    if !request_live(&app, &request_id) {
        return Ok(None);
    }
    Ok(Some(json!({ "name": read.0, "content": read.1 })))
}

#[tauri::command]
pub async fn ssh_install_cancel(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let state = app.state::<SshInstallState>();
    let tasks = state.tasks.lock().unwrap();
    let t = tasks
        .get(&task_id)
        .ok_or_else(|| format!("unknown task {task_id}"))?;
    if t.profile_id != profile_id {
        return Err(format!("unknown task {task_id}"));
    }
    t.cancel.store(true, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub async fn ssh_install_status(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    task_id: String,
) -> Result<serde_json::Value, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let state = app.state::<SshInstallState>();
    let tasks = state.tasks.lock().unwrap();
    let allowed = tasks
        .get(&task_id)
        .is_some_and(|t| t.profile_id == profile_id);
    drop(tasks);
    if !allowed {
        return Err(format!("unknown task {task_id}"));
    }
    state
        .task_snapshot(&task_id)
        .ok_or_else(|| format!("unknown task {task_id}"))
}

#[tauri::command]
pub async fn ssh_known_hosts_list(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<serde_json::Value, String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let shared = app
        .state::<SshInstallState>()
        .shared_known_hosts(&profile_id)?;
    let store = shared.lock().unwrap();
    serde_json::to_value(store.list()).map_err(|e| e.to_string())
}

/// Removing a pin is a trust-anchor downgrade — it goes through the
/// sensitive-confirm window (kind `ssh-hostkey-remove`).
#[tauri::command]
pub async fn ssh_known_hosts_remove(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    host: String,
    port: u16,
) -> Result<(), String> {
    let profile_id = crate::require_window_profile(&window)?.id;
    let shared = app
        .state::<SshInstallState>()
        .shared_known_hosts(&profile_id)?;
    let entry = shared
        .lock()
        .unwrap()
        .check_full(&host, port)
        .ok_or_else(|| format!("no pinned host {host}:{port}"))?;
    let hooks = DesktopHooks {
        app: app.clone(),
        channel: Channel::new(|_| Ok(())),
        cancel: Arc::new(AtomicBool::new(false)),
        session: None,
        params_key: String::new(),
        pending: Mutex::new(HashMap::new()),
        rejected: Mutex::new(std::collections::HashSet::new()),
        allow_default_keys: true,
    };
    hooks
        .confirm(
            "ssh-hostkey-remove",
            "ssh_confirm_hostkey_remove_title",
            "ssh_confirm_hostkey_remove_message",
            vec![
                field("ssh_field_host", format!("{host}:{port}")),
                field("ssh_field_key_type", entry.key_type.clone()),
                field(
                    "ssh_field_hostkey",
                    format!("SHA256:{}", entry.fingerprint_b64),
                ),
            ],
            json!({ "host": host, "port": port }),
        )
        .await?;
    shared.lock().unwrap().remove(&host, port).map(|_| ())?;
    Ok(())
}

// --- credential window commands (invoked by native-ssh-creds.html only) ---

#[tauri::command]
pub async fn ssh_creds_submit(
    app: tauri::AppHandle,
    request_id: String,
    password: Option<String>,
    private_key: Option<String>,
    key_passphrase: Option<String>,
) -> Result<(), String> {
    // Validate FIRST, consume the request only on success: removing the
    // pending request before validation would kill the install on the
    // first typo while the window still offers a retry that can only
    // answer "already-answered" (codex review P2).
    let has_password = password.as_deref().is_some_and(|p| !p.is_empty());
    let has_key = private_key.as_deref().is_some_and(|k| !k.trim().is_empty());
    if !has_password && !has_key {
        return Err("supply a password or a private key".into());
    }
    if password.as_deref().is_some_and(|p| p.len() > 1024)
        || private_key.as_deref().is_some_and(|k| k.len() > 64 * 1024)
        || key_passphrase.as_deref().is_some_and(|p| p.len() > 1024)
    {
        return Err("credential input too long".into());
    }
    // Sanity-parse the key now so a typo fails in the window instead of
    // mid-handshake; the parse error never includes key material.
    if let Some(key) = private_key.as_deref() {
        if russh::keys::decode_secret_key(key, key_passphrase.as_deref()).is_err() {
            return Err("the private key could not be read (wrong format or passphrase)".into());
        }
    }
    let entry = app
        .state::<SshInstallState>()
        .cred_requests
        .lock()
        .unwrap()
        .remove(&request_id)
        .ok_or("unknown or already-answered credential request")?;
    let _ = entry.reply.send(client::HopCredentials {
        username: String::new(), // filled by the engine from the spec
        password: password
            .filter(|p| !p.is_empty())
            .map(zeroize::Zeroizing::new),
        private_key_pem: private_key
            .map(|k| k.to_string())
            .filter(|k| !k.trim().is_empty())
            .map(zeroize::Zeroizing::new),
        key_passphrase: key_passphrase
            .filter(|p| !p.is_empty())
            .map(zeroize::Zeroizing::new),
    });
    let _ = close_creds_window(&app);
    Ok(())
}

#[tauri::command]
pub async fn ssh_creds_cancel(app: tauri::AppHandle, request_id: String) -> Result<(), String> {
    let _ = app
        .state::<SshInstallState>()
        .cred_requests
        .lock()
        .unwrap()
        .remove(&request_id);
    let _ = close_creds_window(&app);
    Ok(())
}

/// Deny the pending credential request when the window is destroyed —
/// never leave the install parked until timeout.
pub fn deny_active_cred_request(app: &tauri::AppHandle) {
    let id = ACTIVE_CRED_REQUEST.lock().unwrap().take();
    if let Some(id) = id {
        let _ = app
            .state::<SshInstallState>()
            .cred_requests
            .lock()
            .unwrap()
            .remove(&id);
        // The oneshot sender drops → the waiting side sees "window closed".
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interaction_slot_is_single_flight() {
        let state = SshInstallState::default();
        assert!(state.claim_interaction().is_ok());
        let second = state.claim_interaction();
        assert!(second.is_err(), "a second interaction must be refused");
        // The guard releases the slot.
        drop(state.interaction_guard());
        assert!(state.claim_interaction().is_ok());
    }

    #[test]
    fn end_session_drops_credentials_and_arms_cancel() {
        let state = SshInstallState::default();
        let cancel = Arc::new(AtomicBool::new(false));
        state.sessions.lock().unwrap().insert(
            "sid".into(),
            WizardSession {
                params_key: "k".into(),
                owner_label: "main".into(),
                creds: HashMap::from([(
                    CredKey {
                        is_jump: false,
                        host: "h".into(),
                        port: 22,
                        username: "u".into(),
                    },
                    client::HopCredentials {
                        username: "u".into(),
                        password: Some(zeroize::Zeroizing::new("pw".into())),
                        private_key_pem: None,
                        key_passphrase: None,
                    },
                )]),
                report: serde_json::Value::Null,
                last_used: std::time::Instant::now(),
                cancel: cancel.clone(),
                pending_request: None,
            },
        );
        state.end_session("sid");
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(cancel.load(Ordering::Relaxed), "the in-flight op must see the cancel");
        // Idempotent on an unknown id.
        state.end_session("sid");
    }

    #[test]
    fn forget_sessions_of_window_only_kills_its_own() {
        let state = SshInstallState::default();
        for (id, label) in [("a", "terminal-1"), ("b", "terminal-2")] {
            state.sessions.lock().unwrap().insert(
                id.into(),
                WizardSession {
                    params_key: "k".into(),
                    owner_label: label.into(),
                    creds: HashMap::new(),
                    report: serde_json::Value::Null,
                    last_used: std::time::Instant::now(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    pending_request: None,
                },
            );
        }
        state.forget_sessions_of_window("terminal-1");
        let sessions = state.sessions.lock().unwrap();
        assert_eq!(sessions.len(), 1);
        assert!(sessions.contains_key("b"));
    }

    #[test]
    fn probe_params_key_covers_jump_and_proxy() {
        let base = engine::ProbeSpec {
            target: client::Endpoint { host: "t".into(), port: 22 },
            username: "u".into(),
            jump_username: None,
            topology: client::Topology::default(),
            expected_platform: None,
        };
        let k1 = probe_params_key(&base);
        // Same params → same key.
        assert_eq!(k1, probe_params_key(&base));
        // expected_platform does NOT participate (probe is platform-free).
        let with_expected = engine::ProbeSpec { expected_platform: Some(engine::TargetPlatform::LinuxAmd64), ..base.clone() };
        assert_eq!(k1, probe_params_key(&with_expected));
        // Any connection-detail change → different key.
        let with_jump = engine::ProbeSpec {
            jump_username: Some("ju".into()),
            topology: client::Topology {
                jump: Some(client::Endpoint { host: "j".into(), port: 22 }),
                proxy_url: None,
            },
            ..base.clone()
        };
        assert_ne!(k1, probe_params_key(&with_jump));
        let with_port = engine::ProbeSpec {
            target: client::Endpoint { host: "t".into(), port: 2222 },
            ..base
        };
        assert_ne!(k1, probe_params_key(&with_port));
    }

    #[test]
    fn artifact_key_parsing() {
        assert_eq!(
            version_from_artifact_key("omtc-linux-amd64-v4.1.36.gz"),
            Some("4.1.36".into())
        );
        assert_eq!(
            version_from_artifact_key("omtc-windows-arm64-v4.1.36.exe.gz"),
            Some("4.1.36".into())
        );
        assert_eq!(
            version_from_artifact_key("omtc-linux-amd64-latest.gz"),
            None
        );
        assert_eq!(
            platform_from_artifact_key("omtc-darwin-arm64-v4.1.36.gz"),
            Some("macos/arm64")
        );
        assert_eq!(
            platform_from_artifact_key("unknown-linux-amd64-v4.3.12"),
            None
        );
    }

    #[test]
    fn endpoint_rejects_smuggled_urls() {
        for bad in [
            json!({"host": "https://evil.example", "port": 22}),
            json!({"host": "evil.example/payload", "port": 22}),
            json!({"host": "user@evil.example", "port": 22}),
            json!({"host": "", "port": 22}),
            json!({"host": "h", "port": 0}),
            json!({"host": "h", "port": 70000}),
        ] {
            assert!(parse_endpoint(&bad, 22).is_err(), "accepted: {bad}");
        }
        assert_eq!(
            parse_endpoint(&json!({"host": "lab.lan"}), 22)
                .unwrap()
                .port,
            22
        );
        assert_eq!(
            parse_endpoint(&json!({"host": "lab.lan", "port": 2222}), 22)
                .unwrap()
                .port,
            2222
        );
    }

    #[test]
    fn probe_spec_requires_jump_username_when_jump_present() {
        let mut v = json!({
            "target": {"host": "t.internal", "port": 22},
            "username": "root",
            "platform": "linux/amd64",
            "topology": {"jump": {"host": "j.internal", "port": 22}},
        });
        assert!(parse_probe_spec(&v).is_err());
        v["jumpUsername"] = json!("bridge");
        assert!(parse_probe_spec(&v).is_ok());
        // …and jumpUsername without a jump is harmless.
        v["topology"] = json!({});
        assert!(parse_probe_spec(&v).is_ok());
    }

    fn authorize_ctx(insecure_server_tls: bool) -> InstallContext {
        InstallContext {
            target: client::Endpoint { host: "box.lan".into(), port: 22 },
            username: "deploy".into(),
            jump: None,
            target_fingerprint_b64: "AAAAfp".into(),
            server_url: "https://omt.test".into(),
            authorized_pubkey: format!("{} me@laptop", pubkey_line(1)),
            pkg_name: "omtc-linux-amd64-v4.1.36.gz".into(),
            pkg_sha256: "0123456789abcdef".repeat(4),
            resume: false,
            insecure_server_tls,
            plain_http_server: false,
        }
    }

    /// A real Ed25519 public key line (32 key bytes = the seed repeated) in
    /// the same wire format the identity tests use — parseable by ssh-key.
    fn pubkey_line(seed: u8) -> String {
        let alg = b"ssh-ed25519";
        let mut wire = Vec::with_capacity(4 + alg.len() + 4 + 32);
        wire.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        wire.extend_from_slice(alg);
        wire.extend_from_slice(&32u32.to_be_bytes());
        wire.extend_from_slice(&[seed; 32]);
        use base64::Engine;
        format!(
            "ssh-ed25519 {}",
            base64::engine::general_purpose::STANDARD.encode(&wire)
        )
    }

    fn row<'a>(req: &'a InstallAuthorizeConfirm, label: &str) -> &'a omtn_confirm::ConfirmField {
        req.fields
            .iter()
            .find(|f| f.label == label)
            .unwrap_or_else(|| panic!("no {label} row"))
    }

    /// issue #16 W5-01: the TLS-verification flag is part of what the user
    /// authorizes. Before the fix the insecure and the verified install
    /// produced byte-identical confirms.
    #[test]
    fn install_authorize_shows_and_binds_insecure_tls() {
        let verified = install_authorize_request(&authorize_ctx(false), true);
        assert_eq!(verified.kind, "ssh-install-authorize");
        assert_eq!(verified.title_key, "ssh_confirm_authorize_title");
        assert_eq!(verified.message_key, "ssh_confirm_authorize_message");
        assert!(verified
            .fields
            .iter()
            .all(|f| f.label != "ssh_field_tls_verify"));
        assert_eq!(verified.payload["insecureServerTls"], json!(false));

        let insecure = install_authorize_request(&authorize_ctx(true), true);
        // Same gate kind — but the warning sits in the most prominent slots:
        // the title, the message, and its own row right after the server.
        assert_eq!(insecure.kind, "ssh-install-authorize");
        assert_eq!(insecure.title_key, "ssh_confirm_authorize_title_insecure");
        assert_eq!(
            insecure.message_key,
            "ssh_confirm_authorize_message_insecure"
        );
        let labels: Vec<&str> = insecure.fields.iter().map(|f| f.label.as_str()).collect();
        let tls_pos = labels
            .iter()
            .position(|l| *l == "ssh_field_tls_verify")
            .expect("the insecure confirm carries a TLS row");
        assert_eq!(labels[tls_pos - 1], "ssh_field_server");
        let row = &insecure.fields[tls_pos];
        assert!(row.value_is_key, "the warning copy is translated, not data");
        assert_eq!(row.value, "ssh_tls_verify_off");
        // …and the flag is bound into what the approval resolves.
        assert_eq!(insecure.payload["insecureServerTls"], json!(true));
        assert_eq!(insecure.payload["target"], json!("box.lan:22"));
        assert_eq!(insecure.payload["sha256"], json!("0123456789abcdef".repeat(4)));
    }

    /// codex round 2: a plain-http server (debug builds, loopback only) is a
    /// risk of its own — the setup token travels unencrypted — and gets its
    /// own wording, distinct from "certificate verification is off".
    #[test]
    fn plain_http_server_gets_its_own_warning() {
        for (own, kind, title, message) in [
            (
                true,
                "ssh-install-authorize",
                "ssh_confirm_authorize_title_plain_http",
                "ssh_confirm_authorize_message_plain_http",
            ),
            (
                false,
                "ssh-install-authorize-foreign-key",
                "ssh_confirm_authorize_title_foreign_key_plain_http",
                "ssh_confirm_authorize_message_foreign_key_plain_http",
            ),
        ] {
            let mut ctx = authorize_ctx(false);
            ctx.plain_http_server = true;
            let request = install_authorize_request(&ctx, own);
            assert_eq!(request.kind, kind);
            assert_eq!(request.title_key, title);
            assert_eq!(request.message_key, message);
            let row = request
                .fields
                .iter()
                .find(|f| f.label == "ssh_field_tls_verify")
                .expect("the plain-http confirm carries a transport row");
            assert!(row.value_is_key);
            assert_eq!(row.value, "ssh_tls_plain_http");
            assert_eq!(request.payload["plainHttpServer"], json!(true));
            assert_eq!(request.payload["insecureServerTls"], json!(false));
        }
        // Plain http WITH "skip certificate verification" ticked (a debug
        // build can tick both): one row, the plain-http one — there is no
        // certificate to verify over plain http (codex round 3).
        let mut ctx = authorize_ctx(true);
        ctx.plain_http_server = true;
        let both = install_authorize_request(&ctx, true);
        assert_eq!(both.title_key, "ssh_confirm_authorize_title_plain_http");
        let rows: Vec<&str> = both
            .fields
            .iter()
            .filter(|f| f.label == "ssh_field_tls_verify")
            .map(|f| f.value.as_str())
            .collect();
        assert_eq!(rows, ["ssh_tls_plain_http"]);
        assert_eq!(both.payload["plainHttpServer"], json!(true));
        assert_eq!(both.payload["insecureServerTls"], json!(true));

        // The verified default carries neither transport row.
        let verified = install_authorize_request(&authorize_ctx(false), true);
        assert!(verified
            .fields
            .iter()
            .all(|f| f.label != "ssh_field_tls_verify"));
        assert_eq!(verified.payload["plainHttpServer"], json!(false));
    }

    /// codex round 2: the plan's server address follows the app's server
    /// root policy — no plain http to an arbitrary host (where the setup
    /// token would travel in clear text) in a release build.
    #[test]
    fn plan_server_url_follows_the_server_root_policy() {
        assert_eq!(
            plan_server_url("https://omt.example/", false).unwrap(),
            "https://omt.example"
        );
        assert_eq!(
            plan_server_url(" https://omt.example ", false).unwrap(),
            "https://omt.example"
        );
        let err = plan_server_url("http://omt.example", false).unwrap_err();
        assert!(err.starts_with("server_url_not_allowed:"), "{err}");
        assert!(err.contains("https"), "{err}");
        for bad in ["ftp://omt.example", "omt.example", ""] {
            assert!(plan_server_url(bad, false).is_err(), "{bad:?}");
        }
        // Debug builds keep the loopback exception the app's own onboarding
        // has — and only for loopback. The emulator alias 10.0.2.2 is not
        // loopback on a desktop: the setup token would still leave the
        // machine in clear (codex round 3).
        assert_eq!(
            plan_server_url("http://127.0.0.1:8080/omt", true).unwrap(),
            "http://127.0.0.1:8080/omt"
        );
        assert!(plan_server_url("http://localhost:8080", true).is_ok());
        for host in ["10.0.2.2", "omt.example", "192.168.1.8"] {
            let err = plan_server_url(&format!("http://{host}:8080"), true).unwrap_err();
            assert!(err.starts_with("server_url_not_allowed:"), "{host}: {err}");
        }
    }

    /// issue #16 W5-02: the user must be able to tell WHICH key is being
    /// authorized. Before the fix the row showed a 16-hex prefix of a hash of
    /// the whole line — comparable with nothing the user can run.
    #[test]
    fn install_authorize_shows_the_full_pubkey_and_its_fingerprint() {
        let ctx = authorize_ctx(false);
        let req = install_authorize_request(&ctx, true);
        let key_row = row(&req, "ssh_field_pubkey");
        // Byte-for-byte the line that lands in authorized_keys — not a prefix.
        assert_eq!(key_row.value, ctx.authorized_pubkey);
        assert!(!key_row.value_is_key, "page-supplied data is never translated");
        assert!(!key_row.value.contains('…'));

        // The standard OpenSSH fingerprint of the KEY (comment excluded).
        let expected = super::super::identity::parse_pubkey_material(&ctx.authorized_pubkey)
            .unwrap()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        let fp_row = row(&req, "ssh_field_pubkey_fp");
        assert_eq!(fp_row.value, expected);
        assert!(expected.starts_with("SHA256:") && expected.len() > 20);
        // Same key + another comment ⇒ same fingerprint (omta appends the
        // client name): the user compares keys, not comments.
        let renamed = InstallContext {
            authorized_pubkey: format!("{} other-client", pubkey_line(1)),
            ..authorize_ctx(false)
        };
        assert_eq!(
            row(&install_authorize_request(&renamed, true), "ssh_field_pubkey_fp").value,
            expected
        );
        assert_ne!(
            row(&install_authorize_request(&authorize_ctx(false), true), "ssh_field_pubkey_fp").value,
            row(&install_authorize_request(
                &InstallContext { authorized_pubkey: pubkey_line(2), ..authorize_ctx(false) },
                false
            ), "ssh_field_pubkey_fp").value
        );
        // The payload binds the exact line that was shown.
        assert_eq!(req.payload["authorizedPubkey"], json!(ctx.authorized_pubkey));
    }

    /// issue #16 W5-02: a key that is not one of this machine's identity
    /// keys is never shown under the normal wording.
    #[test]
    fn install_authorize_foreign_key_gets_its_own_kind_and_wording() {
        let foreign = install_authorize_request(&authorize_ctx(false), false);
        assert_eq!(foreign.kind, "ssh-install-authorize-foreign-key");
        assert_eq!(foreign.title_key, "ssh_confirm_authorize_title_foreign_key");
        assert_eq!(
            foreign.message_key,
            "ssh_confirm_authorize_message_foreign_key"
        );
        let owner = row(&foreign, "ssh_field_pubkey_owner");
        assert!(owner.value_is_key);
        assert_eq!(owner.value, "ssh_pubkey_owner_foreign");
        assert_eq!(foreign.payload["ownKey"], json!(false));
        // The key itself is still shown in full — the user decides on data.
        assert_eq!(row(&foreign, "ssh_field_pubkey").value, authorize_ctx(false).authorized_pubkey);
        assert!(foreign
            .fields
            .iter()
            .all(|f| f.label != "ssh_field_tls_verify"));

        // Own key: the normal kind, and the row says so.
        let own = install_authorize_request(&authorize_ctx(false), true);
        assert_eq!(own.kind, "ssh-install-authorize");
        assert_eq!(own.title_key, "ssh_confirm_authorize_title");
        assert_eq!(own.message_key, "ssh_confirm_authorize_message");
        assert_eq!(row(&own, "ssh_field_pubkey_owner").value, "ssh_pubkey_owner_own");
        assert_eq!(own.payload["ownKey"], json!(true));

        // Both flags compose: the foreign kind stays, the TLS warning adds on.
        let both = install_authorize_request(&authorize_ctx(true), false);
        assert_eq!(both.kind, "ssh-install-authorize-foreign-key");
        assert_eq!(both.title_key, "ssh_confirm_authorize_title_foreign_key_insecure");
        assert_eq!(
            both.message_key,
            "ssh_confirm_authorize_message_foreign_key_insecure"
        );
        assert_eq!(row(&both, "ssh_field_tls_verify").value, "ssh_tls_verify_off");
        assert_eq!(both.payload["insecureServerTls"], json!(true));
        assert_eq!(both.payload["ownKey"], json!(false));
    }

    /// The foreign-key confirm must go through the same gate as every other
    /// sensitive confirm — an unregistered kind would make prepare fail and
    /// the install abort with "unregistered confirmation kind" instead of
    /// prompting.
    #[test]
    fn foreign_key_kind_is_a_registered_sensitive_confirm() {
        assert!(omtn_confirm::SENSITIVE_CONFIRM_KINDS
            .contains(&"ssh-install-authorize-foreign-key"));
        let store = omtn_confirm::ConfirmStore::new();
        let token = store
            .prepare_forced(
                omtn_confirm::ConfirmRequest {
                    kind: "ssh-install-authorize-foreign-key".into(),
                    title: "t".into(),
                    message: "m".into(),
                    fields: vec![],
                },
                json!({}),
            )
            .expect("the foreign-key kind is registered");
        assert!(!token.is_empty());
    }
}
