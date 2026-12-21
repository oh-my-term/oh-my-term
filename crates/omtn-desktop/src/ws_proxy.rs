//! WebSocket proxy for Tauri WebViews.
//!
//! Desktop WebView WebSockets can stall or never complete the TLS/WebSocket
//! handshake in some environments. Route terminal traffic through the Rust
//! side so JS keeps the same WebSocket shape while the actual connection is
//! owned by tokio-tungstenite. The connect/read/send timeout guards live in
//! the shared `crates/ws_proxy_driver.rs`: every `ws_proxy_open` must
//! produce exactly one `:close`, bounded in time, or omta's reconnect
//! machinery (which keys off `onclose`) wedges and browser sessions appear
//! "detached" during sustained network anomalies.

#[path = "device_pool.rs"]
mod device_pool;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

#[path = "../../ws_proxy_driver.rs"]
mod ws_proxy_driver;
#[path = "../../ws_proxy_pending.rs"]
mod ws_proxy_pending;
#[path = "../../ws_proxy_validation.rs"]
mod validation;
use validation::{decode_routing_path, validate_open_req};
pub use validation::{CloseReq, ProxyOverride, SendReq};
use ws_proxy_pending::{Control, Opening};

use self::ws_proxy_driver::{self as driver, Outbound, ProxyEvents};
use tauri::Manager;
use crate::proxy_config::proxy_tunnels as tunnels;
use crate::proxy_config::read_proxy_config_for;
use tunnels::{ProxyMode, ProxyUrl};

/// One live proxy connection, owned by the window that opened it (issue #18).
/// `id` is renderer-chosen, so ownership — not the id — decides who may
/// send/close and who receives the frame events.
struct Conn {
    tx: Control,
    pending: bool,
    window_label: String,
    profile_id: String,
    target_profile_id: String,
    terminal_session: Option<String>,
}

/// Connection ids are renderer-chosen, so the map key must carry the
/// profile too — otherwise two profiles picking the same id would collide
/// (availability) and the second profile would learn the id is "taken".
fn conn_key(profile_id: &str, id: &str) -> String {
    format!("{profile_id}\u{0}{id}")
}

fn conns() -> &'static Mutex<HashMap<String, Conn>> {
    static CONNS: OnceLock<Mutex<HashMap<String, Conn>>> = OnceLock::new();
    CONNS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Default)]
struct WindowDocState {
    generations: HashMap<String, u64>,
    queued_opens: HashMap<(String, String), VecDeque<u64>>,
}

fn doc_state() -> &'static Mutex<WindowDocState> {
    static DOC_STATE: OnceLock<Mutex<WindowDocState>> = OnceLock::new();
    DOC_STATE.get_or_init(|| Mutex::new(WindowDocState::default()))
}

/// Capture the window's document generation synchronously on the IPC thread
/// before `ws_proxy_open` crosses into the async runtime.
pub(crate) fn record_open_generation(window_label: &str, id: &str) -> u64 {
    let mut state = doc_state().lock().unwrap();
    let gen = *state.generations.get(window_label).unwrap_or(&0);
    let key = (window_label.to_owned(), id.to_owned());
    if !state.queued_opens.contains_key(&key) && state.queued_opens.len() >= 256 {
        if let Some(evict) = state.queued_opens.keys().next().cloned() {
            state.queued_opens.remove(&evict);
        }
    }
    let queue = state.queued_opens.entry(key).or_default();
    if queue.len() >= 64 {
        queue.pop_front();
    }
    // If an unpolled pre-reload open with the exact same (window, id) is still
    // queued, taint the colliding entry so the stale task can never steal the
    // new document's generation (fail closed; client reconnects with a fresh id).
    let stamped = if queue.iter().any(|&g| g < gen) {
        gen.saturating_sub(1)
    } else {
        gen
    };
    queue.push_back(stamped);
    stamped
}

pub(crate) fn wrap_invoke_handler<R, F>(
    handler: F,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static
where
    R: tauri::Runtime,
    F: Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        if invoke.message.command() == "ws_proxy_open" {
            if let tauri::ipc::InvokeBody::Json(body) = invoke.message.payload() {
                if let Some(id) = body
                    .get("req")
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                {
                    record_open_generation(invoke.message.webview().label(), id);
                }
            }
        }
        handler(invoke)
    }
}

fn take_open_generation(window_label: &str, id: &str) -> Option<u64> {
    let mut state = doc_state().lock().unwrap();
    let key = (window_label.to_owned(), id.to_owned());
    let popped = state.queued_opens.get_mut(&key).and_then(VecDeque::pop_front);
    if state.queued_opens.get(&key).is_some_and(VecDeque::is_empty) {
        state.queued_opens.remove(&key);
    }
    popped
}

fn verify_window_generation(window_label: &str, expected_gen: Option<u64>) -> Result<(), String> {
    let Some(expected) = expected_gen else {
        return Err("websocket open cancelled by page navigation".into());
    };
    let state = doc_state().lock().unwrap();
    let current = *state.generations.get(window_label).unwrap_or(&0);
    if current != expected {
        return Err("websocket open cancelled by page navigation".into());
    }
    Ok(())
}

/// `ProxyEvents` that delivers frames to ONE window via `emit_to`, never a
/// process-wide broadcast. Without this a frame id collision (or a malicious
/// id guess) could leak terminal traffic into another profile's window.
struct WindowScopedEvents {
    app: tauri::AppHandle,
    window_label: String,
}

impl ProxyEvents for WindowScopedEvents {
    fn proxy_path(&self, id: &str, path: &str) {
        crate::emit_to_window(
            &self.app,
            &self.window_label,
            &format!("ws-proxy:{id}:path"),
            serde_json::json!({ "path": path }),
        );
    }

    fn proxy_open(&self, id: &str) {
        crate::emit_to_window(
            &self.app,
            self.window_label.as_str(),
            &format!("ws-proxy:{id}:open"),
            serde_json::json!({}),
        );
    }

    fn proxy_message(&self, id: &str, data: &[u8], binary: bool) {
        crate::emit_to_window(
            &self.app,
            self.window_label.as_str(),
            &format!("ws-proxy:{id}:message"),
            serde_json::json!({
                "dataB64": driver::b64_encode(data),
                "binary": binary,
            }),
        );
    }

    fn proxy_close(&self, id: &str, code: u16, reason: &str) {
        crate::emit_to_window(
            &self.app,
            self.window_label.as_str(),
            &format!("ws-proxy:{id}:close"),
            serde_json::json!({ "code": code, "reason": reason }),
        );
    }

    fn proxy_error(&self, id: &str, error: &str) {
        crate::emit_to_window(
            &self.app,
            self.window_label.as_str(),
            &format!("ws-proxy:{id}:error"),
            serde_json::json!({ "error": error }),
        );
    }
}

#[derive(serde::Deserialize)]
pub struct OpenReq {
    pub id: String,
    pub url: String,
    #[serde(default, rename = "profileId")]
    pub profile_id: Option<String>,
    #[serde(default, rename = "accountEndpointId")]
    pub account_endpoint_id: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub protocols: Vec<String>,
    /// Per-connection proxy override (#3): omta resolves the DEVICE's
    /// effective proxy and passes it here; absent (old omta) = the shell's
    /// global config decides. Only the PATH changes — the target stays
    /// origin-pinned above either way.
    #[serde(default)]
    pub proxy: Option<ProxyOverride>,
    /// Per-connection P2P policy propagated from omta (global toggle + per-device
    /// disable + proxy-forces-relay). Missing means disabled.
    #[serde(default, rename = "p2pEnabled")]
    pub p2p_enabled: Option<bool>,
}

/// Resolve the effective proxy for this connection: the override when
/// present, else the shell's global config. `Ok(None)` = connect directly.
#[cfg(test)]
fn effective_proxy(
    override_spec: &Option<ProxyOverride>,
    target_host: &str,
    target_port: u16,
) -> Result<Option<ProxyUrl>, String> {
    effective_proxy_for(
        crate::omtn_profiles::DEFAULT_PROFILE_ID,
        override_spec,
        target_host,
        target_port,
    )
}

fn effective_proxy_for(
    profile_id: &str,
    override_spec: &Option<ProxyOverride>,
    target_host: &str,
    target_port: u16,
) -> Result<Option<ProxyUrl>, String> {
    let owned;
    let (mode, url): (&str, &str) = match override_spec {
        Some(spec) => (spec.mode.as_str(), spec.url.as_str()),
        None => {
            owned = read_proxy_config_for(profile_id);
            (owned.0.as_str(), owned.1.as_str())
        }
    };
    match ProxyMode::parse(mode) {
        Some(ProxyMode::None) => Ok(None),
        Some(ProxyMode::System) => Ok(tunnels::system_proxy_for(target_host, target_port)),
        // r3-f (review omtn-p3d-r3 [P1]): the SAME unusable-custom verdict as
        // the WebView/updater legs (parse failure, or a host the save policy
        // would refuse) — the tunnel errors, it must never fall back to a
        // direct or system-proxy dial for a config the shell cannot vet.
        Some(ProxyMode::Custom) => crate::proxy_config::parse_custom_proxy_url(url)
            .map(Some)
            .ok_or_else(|| {
                // r3-j (review omtn-p3d-r7 [P2]): this is a REFUSAL path —
                // the value has already failed the gate, so do not hand an
                // unbounded string to the display parser either. Over the
                // raw cap the error simply carries no address.
                format!(
                    "custom proxy egress unavailable (endpoint unusable): {}",
                    ProxyUrl::redact_within(url, tunnels::MAX_INPUT_BYTES)
                )
            }),
        None => Err(format!("unknown proxy mode: {mode}")),
    }
}

fn terminal_session(path: &str) -> Option<String> {
    let path = decode_routing_path(path)?;
    let (_, session) = path.rsplit_once("/ws/terminal/")?;
    crate::valid_session_id(session).then(|| session.to_owned())
}

pub(crate) fn terminal_owner(profile_id: &str, session_id: &str) -> Option<String> {
    conns().lock().unwrap().values().find(|conn| {
        conn.target_profile_id == profile_id && conn.terminal_session.as_deref() == Some(session_id)
    }).map(|conn| conn.window_label.clone())
}

#[tauri::command]
pub async fn ws_proxy_open(
    window: tauri::WebviewWindow,
    mut req: OpenReq,
    shared_mux: Option<bool>,
) -> Result<(), String> {
    tracing::info!("ws_proxy_open: id={} url={}", req.id, req.url);
    let window_label = window.label().to_owned();
    let expected_gen = take_open_generation(&window_label, &req.id);
    let owner = crate::require_window_profile(&window)?;
    let profile = if let Some(id) = &req.profile_id {
        if !req.headers.is_empty() || req.proxy.is_some() {
            return Err("workspace sockets use the target profile's connection settings".into());
        }
        crate::workspace_profile_or_owner(&window, id)?
    } else {
        owner.clone()
    };
    let key = conn_key(&owner.id, &req.id);
    let mut opening = Opening::reserve_if(
        conns(),
        &key,
        &req.id,
        || verify_window_generation(&window_label, expected_gen),
        |tx| Conn {
            tx, pending: true,
            window_label: window_label.clone(),
            profile_id: owner.id.clone(),
            target_profile_id: profile.id.clone(),
            terminal_session: None,
        },
    )?;
    let auth_gen = crate::desktop_profile_auth_gen(&profile.id);
    // The registry entry is the canonical API root (immutable after
    // creation); the profile copy of desktop.json is not consulted here.
    let account_direct = if let Some(id) = &req.account_endpoint_id {
        if !req.headers.is_empty() || !req.protocols.is_empty() || req.proxy.is_some() {
            return Err("an account direct connection uses its registered address".into());
        }
        Some(opening.wait(crate::workspace_account_direct_endpoint(&profile, id)).await??)
    } else {
        None
    };
    let direct_device = account_direct
        .as_ref()
        .or(profile.direct_device.as_ref())
        .cloned();
    if let Some(device) = direct_device.as_ref() {
        if req.url != device.ws_url() || !req.headers.is_empty() || !req.protocols.is_empty() {
            return Err("direct WebSocket must match the profile's device endpoint".into());
        }
    } else {
        validate_open_req(&req, Some(&profile.web_base_url))?;
        if req.profile_id.is_some() {
            req.protocols = crate::omtn_workspace::socket_protocols(
                &profile.web_base_url, &req.url, &req.protocols, &crate::workspace_auth(&profile.id)?,
            )?;
        }
    }

    let mut resolved_proxy = None;
    let dial = driver::Dial::prepare(&req.url, &req.protocols, None, |host, port| {
        if direct_device.is_some() {
            Ok(None)
        } else {
            resolved_proxy = effective_proxy_for(&profile.id, &req.proxy, host, port)?;
            Ok(resolved_proxy.clone())
        }
    })?;
    let app_bg = window.app_handle().clone();
    let id = req.id.clone();
    let terminal_session = terminal_session(dial.request.uri().path());
    let state = app_bg.state::<crate::ProfilesState>();
    let lifecycle = state.lifecycle.lock().unwrap();
    let current = crate::workspace_profile_or_owner(&window, &profile.id)?;
    if crate::require_window_profile(&window)?.id != owner.id
        || current.web_base_url != profile.web_base_url
        || current.direct_device != profile.direct_device
        || crate::desktop_profile_auth_gen(&profile.id) != auth_gen
    {
        return Err("account context changed while opening the socket".into());
    }
    let p2p = req.p2p_enabled.unwrap_or(false);
    let route = if shared_mux == Some(true) {
        use sha2::{Digest, Sha256};
        let path = dial.request.uri().path();
        if direct_device.is_none() && !path.rsplit_once("/ws/device/")
            .is_some_and(|(_, id)| !id.is_empty() && !id.contains('/')) {
            return Err("sharing requires a device endpoint".into());
        }
        Some(device_pool::Route {
            owner: owner.id.clone(), profile: profile.id.clone(), generation: auth_gen,
            url: req.url.clone(), protocols_hash: Sha256::digest(req.protocols.join(", ")).into(),
            proxy: resolved_proxy, direct: direct_device.clone(),
            endpoint: req.account_endpoint_id.clone(), p2p,
        })
    } else { None };
    let input = opening.admit(|map| {
        verify_window_generation(&window_label, expected_gen)?;
        if let Some(sid) = terminal_session.as_deref() {
            let split = window_label.starts_with("terminal-split-");
            let occupied = map.values().any(|conn| {
                conn.target_profile_id == profile.id
                    && conn.window_label != window_label
                    && conn.terminal_session.as_deref() == Some(sid)
                    && (split || conn.window_label.starts_with("terminal-split-"))
            });
            if occupied {
                return Err("terminal-session-in-use".to_owned());
            }
        }
        let conn = map.get_mut(&key).unwrap();
        conn.terminal_session = terminal_session;
        conn.pending = false;
        Ok(())
    })?;
    let events = WindowScopedEvents {
        app: app_bg.clone(),
        window_label,
    };
    let account = account_direct
        .filter(|d| d.tailscale.is_some() && !profile.web_base_url.trim().is_empty())
        .and_then(|_| crate::workspace_auth(&profile.id).ok())
        .map(|token| driver::RelayAccount {
            root: profile.web_base_url.clone(),
            token,
            egress: Box::new(move || crate::proxy_config::egress_for_updater_for(&profile.id)),
        });
    let shared = route.map(|r| device_pool::join(r, &key));
    drop(lifecycle);
    tokio::spawn(async move {
        if let Some((mut member, start)) = shared {
            if let Some((router, physical_rx)) = start {
                tokio::spawn(async move {
                    dial.run(&router, "device", physical_rx, direct_device, account, p2p).await;
                });
            }
            let refresh = || crate::emit_to_window(
                &events.app, &events.window_label, &format!("ws-proxy:{id}:catalog"),
                serde_json::json!({}),
            );
            input.run(&events, &id, |rx| member.run(&events, &id, rx, refresh)).await;
        } else {
            input.run(&events, &id, |rx| dial.run(&events, &id, rx, direct_device, account, p2p)).await;
        }
        conns().lock().unwrap().remove(&key);
    });
    Ok(())
}

/// A window may only touch connections it opened (same label). A reused
/// label (closed and reopened `terminal-N`) is a different document but the
/// same window slot; allowing it to clean up its own stale ids is the safer
/// side of the tradeoff — it can never reach ANOTHER window's connection.
fn send_owned(
    profile_id: &str,
    label: &str,
    id: &str,
    message: Outbound,
) -> Result<(), String> {
    let map = conns().lock().unwrap();
    let conn = map
        .get(&conn_key(profile_id, id))
        .ok_or_else(|| format!("ws id not found: {id}"))?;
    if conn.window_label != label || conn.profile_id != profile_id {
        return Err(format!("ws id {id} belongs to another window"));
    }
    if conn.pending && !matches!(message, Outbound::Close { .. }) {
        return Err("websocket is still opening".into());
    }
    conn.tx.send(message).map_err(|_| format!("ws id closed: {id}"))
}

/// Close every connection opened by a window that is being destroyed. The
/// driver owns the socket and removes the map entry after its terminal
/// event; without this an in-flight WS task outlives its page.
pub(crate) fn close_connections_for_window(label: &str) {
    // Lock order: `conns()` before `doc_state()`, matching `reserve_if` and `admit`.
    let mut map = conns().lock().unwrap();
    {
        let mut state = doc_state().lock().unwrap();
        let entry = state.generations.entry(label.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    for conn in map.values_mut() {
        if conn.window_label == label {
            conn.tx.revoke("window closed");
        }
    }
}

pub(crate) fn close_connections_for_profile(profile_id: &str) {
    for conn in conns().lock().unwrap().values_mut() {
        if conn.target_profile_id == profile_id || (conn.pending && conn.profile_id == profile_id) {
            conn.tx.revoke("profile closed");
        }
    }
}

#[tauri::command]
pub async fn ws_proxy_claim(window: tauri::WebviewWindow, id: String, sid: String) -> Result<bool, String> {
    let owner = crate::require_window_profile(&window)?;
    let key = conn_key(&owner.id, &id);
    let map = conns().lock().unwrap();
    let conn = map.get(&key).ok_or("socket closed")?;
    if conn.pending || conn.tx.is_revoked() || conn.window_label != window.label()
        || sid.is_empty() || sid.len() > 512 || sid.starts_with('@') {
        return Err("invalid device channel".into());
    }
    Ok(device_pool::reserve(&key, &sid))
}

#[tauri::command]
pub async fn ws_proxy_send(
    window: tauri::WebviewWindow,
    req: SendReq,
) -> Result<(), String> {
    let msg = if req.binary {
        Outbound::Binary(driver::b64_decode(&req.data_b64)?)
    } else {
        let bytes = driver::b64_decode(&req.data_b64)?;
        let s = String::from_utf8(bytes).map_err(|e| format!("utf8: {e}"))?;
        Outbound::Text(s)
    };
    send_owned(&crate::require_window_profile(&window)?.id, window.label(), &req.id, msg)
}

#[tauri::command]
pub async fn ws_proxy_close(
    window: tauri::WebviewWindow,
    req: CloseReq,
) -> Result<(), String> {
    let close = Outbound::Close { code: req.code, reason: req.reason };
    send_owned(&crate::require_window_profile(&window)?.id, window.label(), &req.id, close)
}

#[cfg(test)]
mod tests {
    use super::*;

    // proxy_tunnels 下沉 omt-common 后其 cfg(test) 内部锁跨 crate 不可见
    // ——本模块的 env 敏感测试用自己的锁串行。
    static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[tokio::test]
    async fn window_and_profile_cancellation_are_scoped_during_lookup() {
        let key = conn_key("owner", "pending-test");
        let reserve = || Opening::reserve(conns(), &key, "pending-test", |tx| Conn {
            tx, pending: true, window_label: "test-window".into(),
            profile_id: "owner".into(), target_profile_id: "target".into(),
            terminal_session: None,
        }).unwrap();
        let mut pending = reserve();
        let close = || Outbound::Close { code: 1000, reason: String::new() };
        assert!(send_owned("owner", "other-window", "pending-test", close()).is_err());
        assert!(send_owned("other-profile", "test-window", "pending-test", close()).is_err());
        assert!(send_owned("owner", "test-window", "pending-test", Outbound::Binary(vec![])).is_err());
        close_connections_for_window("other-window");
        close_connections_for_profile("other-profile");
        pending.wait(std::future::ready(())).await.unwrap();
        close_connections_for_window("test-window");
        assert!(pending.admit(|_| panic!("destroyed window admitted")).is_err());
        for profile in ["owner", "target"] {
            let mut pending = reserve();
            close_connections_for_profile(profile);
            assert!(pending.wait(std::future::ready(())).await.is_err());
            assert!(pending.admit(|_| panic!("revoked lookup admitted")).is_err());
        }
        let pending = reserve();
        send_owned("owner", "test-window", "pending-test", close()).unwrap();
        assert!(pending.admit(|_| panic!("closed id admitted")).is_err());
        for window in [true, false] {
            let input = reserve().admit(|map| {
                map.get_mut(&key).unwrap().pending = false;
                Ok(())
            }).unwrap();
            close_connections_for_window("other-window");
            close_connections_for_profile("other-profile");
            assert!(!conns().lock().unwrap()[&key].tx.is_revoked());
            if window {
                close_connections_for_window("test-window");
            } else {
                close_connections_for_profile("target");
            }
            assert!(send_owned("owner", "test-window", "pending-test", Outbound::Text("late".into())).is_err());
            drop(input);
            conns().lock().unwrap().remove(&key);
        }
        assert!(!conns().lock().unwrap().contains_key(&key));
    }

    // --- proxy resolution (#3) -------------------------------------------

    fn override_spec(mode: &str, url: &str) -> Option<ProxyOverride> {
        Some(ProxyOverride {
            mode: mode.to_string(),
            url: url.to_string(),
        })
    }

    #[test]
    fn effective_proxy_resolution_matrix() {
        let _env = ENV_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // none → direct
        assert_eq!(
            effective_proxy(&override_spec("none", ""), "h", 443).unwrap(),
            None
        );
        // custom needs a parseable URL; the error carries the safe display
        // (r3-i: an unparseable value yields NOTHING — never raw bytes that
        // could still hold the password).
        let err = effective_proxy(&override_spec("custom", "http://u:p@"), "h", 443).unwrap_err();
        assert!(!err.contains("u:p"), "{err}");
        assert!(err.ends_with(": "), "no unsafe display after the label: {err}");
        // r3-f (review omtn-p3d-r3 [P1]): the SAME unusable verdict as the
        // WebView/updater legs — a host the save policy would refuse never
        // dials (it would be resolved as a literal DNS name).
        let err = effective_proxy(&override_spec("custom", "socks5://bücher.example:1080"), "h", 443)
            .unwrap_err();
        assert!(err.contains("egress unavailable"), "{err}");
        let err =
            effective_proxy(&override_spec("custom", "socks5://b%C3%BCcher.example:1080"), "h", 443)
                .unwrap_err();
        assert!(err.contains("egress unavailable"), "{err}");
        // credentials in a VALID url parse fine (display form stays redacted)
        let proxy = effective_proxy(&override_spec("custom", "http://u:p@h:1"), "h", 443)
            .unwrap()
            .unwrap();
        assert_eq!(proxy.display, "http://***@h:1");
        let proxy = effective_proxy(&override_spec("custom", "socks5://h:1080"), "h", 443)
            .unwrap()
            .unwrap();
        assert!(proxy.is_socks5());
        // r3-h (review omtn-p3d-r5 [P1]): the per-device override omta
        // passes is subject to the same gate. A legal `socks5h` alias and a
        // mixed-case HTTP host used to be refused here too.
        let proxy =
            effective_proxy(&override_spec("custom", "socks5h://Proxy.INVALID:1080"), "h", 443)
                .unwrap()
                .unwrap();
        assert!(proxy.is_socks5());
        // A non-special scheme's host keeps its spelling (the URL parser
        // only lowercases special-scheme hosts); DNS is case-insensitive.
        assert_eq!(proxy.endpoint(), "socks5://Proxy.INVALID:1080");
        let proxy =
            effective_proxy(&override_spec("custom", "HTTP://Proxy.INVALID:8080"), "h", 443)
                .unwrap()
                .unwrap();
        assert_eq!(proxy.endpoint(), "http://proxy.invalid:8080");
        // unknown mode → error naming it
        assert!(effective_proxy(&override_spec("bogus", ""), "h", 443).is_err());
        // system: no env → direct; with env → the env proxy, minus no_proxy
        for k in [
            "https_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "ALL_PROXY",
            "http_proxy",
            "HTTP_PROXY",
            "no_proxy",
            "NO_PROXY",
        ] {
            std::env::remove_var(k);
        }
        assert_eq!(
            effective_proxy(&override_spec("system", ""), "omts.example", 443).unwrap(),
            None
        );
        std::env::set_var("https_proxy", "http://proxy.lan:3128");
        let proxy = effective_proxy(&override_spec("system", ""), "omts.example", 443)
            .unwrap()
            .unwrap();
        assert_eq!(proxy.endpoint(), "http://proxy.lan:3128");
        std::env::set_var("no_proxy", "omts.example");
        assert_eq!(
            effective_proxy(&override_spec("system", ""), "omts.example", 443).unwrap(),
            None
        );
        std::env::remove_var("no_proxy");
        std::env::remove_var("https_proxy");
    }

    /// r3-i (review omtn-p3d-r6 [P2]): the settings save and the per-device
    /// override are the two entries that accept a custom proxy URL, and they
    /// must reach the SAME verdict for the same input. The save used to
    /// parse the raw string (tunnel parser: no-port IPv6 and >4 KiB refused)
    /// while the override normalized first (both accepted).
    #[test]
    fn the_save_and_device_override_entries_agree_on_custom_inputs() {
        use crate::proxy_config::{
            proxy_config_set_with, read_proxy_config_at, ProxyCredentials,
            PROXY_ENDPOINT_INVALID_PREFIX,
        };
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("desktop.json");
        let credentials = ProxyCredentials::default();

        // (a) Bracketed IPv6 with no explicit port: BOTH accept, and both
        // work on the canonical explicit-port form.
        let saved =
            proxy_config_set_with(Some(&store), &credentials, "custom", "http://[::1]").unwrap();
        assert_eq!(saved.mode, "custom");
        assert_eq!(read_proxy_config_at(Some(&store)).1, "http://[::1]:80");
        let from_override = effective_proxy(&override_spec("custom", "http://[::1]"), "h", 443)
            .unwrap()
            .unwrap();
        assert_eq!(from_override.endpoint(), "http://[::1]:80");

        // (b) 4119 raw bytes with a leading-zero port: BOTH refuse — the
        // ORIGINAL-length rule is one policy, not a save-only accident.
        let raw = format!(
            "http://proxy.invalid:{}3128",
            "0".repeat(4119 - "http://proxy.invalid:3128".len())
        );
        assert_eq!(raw.len(), 4119, "test setup");
        let save_err =
            proxy_config_set_with(Some(&store), &credentials, "custom", &raw).unwrap_err();
        assert!(save_err.starts_with(PROXY_ENDPOINT_INVALID_PREFIX), "{save_err}");
        let override_err = effective_proxy(&override_spec("custom", &raw), "h", 443).unwrap_err();
        assert!(override_err.contains("egress unavailable"), "{override_err}");
        assert!(!save_err.contains(&"0".repeat(64)), "{save_err}");
        assert!(!override_err.contains(&"0".repeat(64)), "{override_err}");
        // The refused save left the previous canonical endpoint alone.
        assert_eq!(read_proxy_config_at(Some(&store)).1, "http://[::1]:80");

        // (c) Raw under the cap but the rebuilt form (explicit port) over
        // it: BOTH refuse the same way.
        let at_cap = format!(
            "http://u:{}@proxy.lan",
            "p".repeat(4096 - "http://u:@proxy.lan".len())
        );
        assert_eq!(at_cap.len(), 4096, "test setup");
        assert!(
            proxy_config_set_with(Some(&store), &credentials, "custom", &at_cap).is_err(),
            "the save must refuse the over-cap rebuilt address"
        );
        assert!(
            effective_proxy(&override_spec("custom", &at_cap), "h", 443).is_err(),
            "the override must refuse it too"
        );
    }

    // A local CONNECT-speaking proxy. Returns the bound address plus a
    // oneshot carrying the RAW request head the client sent — the framing
    // assertions (method line, Host, Proxy-Authorization) are the point:
    // this is the CONNECT injection-surface regression pin.
    async fn spawn_connect_proxy(
        status_line: &'static str,
    ) -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 1024];
                let mut seen = Vec::new();
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    if seen.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&seen).to_string());
                sock.write_all(
                    format!("HTTP/1.1 {status_line}\r\nContent-Length: 0\r\n\r\n").as_bytes(),
                )
                .await
                .ok();
                // keep the connection open until the client drops it
                let mut sink = vec![0u8; 64];
                loop {
                    match sock.read(&mut sink).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        });
        (addr, rx)
    }

    #[tokio::test]
    async fn connect_tunnel_http_proxy_refused_fails_with_redacted_origin() {
        let (addr, req_rx) = spawn_connect_proxy("403 Forbidden").await;
        let proxy = ProxyUrl::parse(&format!("http://{addr}")).unwrap();
        let err = tunnels::tunnel_stream(&proxy, "omts.example", 443, driver::WS_CONNECT_TIMEOUT)
            .await
            .unwrap_err();
        assert!(err.contains("403 Forbidden"), "{err}");
        assert!(err.contains(&format!("http://{addr}")), "{err}");
        // the refused path still sent a correctly-framed CONNECT
        let req = req_rx.await.unwrap();
        assert!(
            req.starts_with("CONNECT omts.example:443 HTTP/1.1\r\n"),
            "{req}"
        );
        assert!(req.contains("\r\nHost: omts.example:443\r\n"), "{req}");
    }

    #[tokio::test]
    async fn connect_tunnel_http_proxy_success_yields_stream() {
        let (addr, req_rx) = spawn_connect_proxy("200 Connection established").await;
        let proxy = ProxyUrl::parse(&format!("http://user:pass@{addr}")).unwrap();
        let stream =
            tunnels::tunnel_stream(&proxy, "omts.example", 443, driver::WS_CONNECT_TIMEOUT).await;
        assert!(stream.unwrap().nodelay().unwrap());
        // framing: method line to the pinned target, Basic auth from the URL
        // userinfo (base64 of "user:pass").
        let req = req_rx.await.unwrap();
        assert!(
            req.starts_with("CONNECT omts.example:443 HTTP/1.1\r\n"),
            "{req}"
        );
        assert!(req.contains("\r\nHost: omts.example:443\r\n"), "{req}");
        assert!(
            req.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"),
            "{req}"
        );
    }

    #[tokio::test]
    async fn connect_tunnel_rejects_2xx_looking_reason_phrases() {
        // "403 Forbidden: 2FA required" must NOT read as a tunnel (the old
        // `contains(" 2")` check did).
        let (addr, _req) = spawn_connect_proxy("403 Forbidden: 2FA required").await;
        let proxy = ProxyUrl::parse(&format!("http://{addr}")).unwrap();
        let err = tunnels::tunnel_stream(&proxy, "omts.example", 443, driver::WS_CONNECT_TIMEOUT)
            .await
            .unwrap_err();
        assert!(err.contains("403 Forbidden: 2FA required"), "{err}");
    }

    #[test]
    fn terminal_ownership_uses_the_decoded_session_within_a_mount() {
        assert_eq!(
            terminal_session("/team%20space/n17/ws/terminal/s%2D1").as_deref(),
            Some("s-1")
        );
        assert!(terminal_session("/team%20space/ws/terminal/s%2F1").is_none());
        assert!(terminal_session("/team%20space/ws/device/d").is_none());
    }

    /// r3-i (review omtn-p3d-r6 [P2]): the WS error is a display path too.
    /// A rejected override URL with credentials and a suffix must surface
    /// only scheme/host/port with the placeholder.
    #[test]
    fn the_ws_error_shows_only_the_safe_authority() {
        let raw = "http://u:sekrit@proxy.invalid:3128/connect?marker=sample";
        let err = effective_proxy(&override_spec("custom", raw), "h", 443).unwrap_err();
        assert!(err.contains("http://***@proxy.invalid:3128"), "{err}");
        assert!(
            !err.contains("sekrit") && !err.contains("marker") && !err.contains("connect"),
            "{err}"
        );
    }

    /// r3-j (review omtn-p3d-r7 [P2]): a REFUSED over-long value must not be
    /// handed to the display parser either. The error carries no address.
    #[test]
    fn the_ws_refusal_does_not_parse_an_overlong_value() {
        let raw = format!(
            "http://{}.invalid:80",
            "z".repeat(tunnels::MAX_INPUT_BYTES)
        );
        assert!(raw.len() > tunnels::MAX_INPUT_BYTES);
        let err = effective_proxy(&override_spec("custom", &raw), "h", 443).unwrap_err();
        assert_eq!(
            err, "custom proxy egress unavailable (endpoint unusable): ",
            "the bounded display must skip the parser, not echo the host"
        );
        assert!(!err.contains("zzz"), "address fragment echoed: {err}");
    }

    #[tokio::test]
    async fn reload_before_open_starts_rejects_stale_open_and_allows_new_document() {
        let label = "win-doc-gen-test";
        let _recorded = record_open_generation(label, "ws-stale");
        // Page reloads before the queued async open executes its first line.
        close_connections_for_window(label);

        let taken_stale = take_open_generation(label, "ws-stale");
        let key_stale = conn_key("prof", "ws-stale");
        let stale_res = Opening::reserve_if(
            conns(),
            &key_stale,
            "ws-stale",
            || verify_window_generation(label, taken_stale),
            |tx| Conn {
                tx,
                pending: true,
                window_label: label.to_owned(),
                profile_id: "prof".into(),
                target_profile_id: "prof".into(),
                terminal_session: None,
            },
        );
        assert!(stale_res.is_err(), "stale open after reload must be rejected");
        assert!(!conns().lock().unwrap().contains_key(&key_stale));

        // New document captures the bumped generation and is admitted cleanly.
        let fresh_gen = record_open_generation(label, "ws-fresh");
        let taken_fresh = take_open_generation(label, "ws-fresh");
        assert_eq!(taken_fresh, Some(fresh_gen));
        let key_fresh = conn_key("prof", "ws-fresh");
        let opening = Opening::reserve_if(
            conns(),
            &key_fresh,
            "ws-fresh",
            || verify_window_generation(label, taken_fresh),
            |tx| Conn {
                tx,
                pending: true,
                window_label: label.to_owned(),
                profile_id: "prof".into(),
                target_profile_id: "prof".into(),
                terminal_session: None,
            },
        )
        .expect("fresh document open must reserve");
        let _input = opening
            .admit(|map| {
                verify_window_generation(label, taken_fresh)?;
                map.get_mut(&key_fresh).unwrap().pending = false;
                Ok(())
            })
            .expect("fresh document open must admit");
        conns().lock().unwrap().remove(&key_fresh);
    }
}
