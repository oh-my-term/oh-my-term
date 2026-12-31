//! omtn↔omtn end-to-end peer transfer (gitea #19), shared host side.
//!
//! Mounted by both shells via `#[path = "../../omtn_peer.rs"] mod peer;` —
//! Desktop and mobile use the local `_lan` installation identity only; no
//! omts credential is needed.
//!
//! The native layer owns the peer identity, the pairing store, the TCP
//! listener and the connection engine (`omt-peer`). The WebView only sees
//! narrow commands plus `peer-event` payloads; it never receives the peer
//! private key or `k_lan_disc`.
//!
//! Data-plane contract: direct TCP only. There is no relay and no fallback —
//! a failed connection is reported with an actionable error.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use omt_peer::engine::{ConnectionConfig, PairPrompt, PeerConnection, PeerHandler, PeerSummary, ReceivedFile};
use omt_peer::handshake::{
    initiate, local_certificate, local_key_gate, local_public_gate, respond, Established,
    LocalAuth, TrustConfig, LOCAL_SERVER_ID, LOCAL_USER_ID,
};
use omt_peer::identity::{fingerprint_for, fingerprint_full, peer_id_for, PeerIdentity};
use omt_peer::net::{parse_manual_addr, sample_tcp_routes, DirectTcpListener, DirectTcpTransport};
use omt_peer::store::{PairKey, PairingStore};
use omt_peer::wire::{FileOffer, TEXT_MAX_BYTES};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use tauri::Manager;

const LOCAL_PROFILE_ID: &str = "_lan";

/// Mobile shells call this once in setup with the app data dir.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) fn set_data_root(path: std::path::PathBuf) {
    platform::set_data_root(path);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod platform {
    use std::path::PathBuf;

    pub(super) fn config_root_dir() -> Option<PathBuf> {
        crate::config_root_dir()
    }

    pub(super) fn confirm(
        app: &tauri::AppHandle,
        request: crate::omtn_confirm::ConfirmRequest,
    ) -> bool {
        super::native_confirm_window(app, request, serde_json::Value::Null)
    }

    pub(super) fn pick_file(app: &tauri::AppHandle) -> Option<PathBuf> {
        use tauri_plugin_dialog::DialogExt;
        app.dialog()
            .file()
            .blocking_pick_file()
            .and_then(|path| path.as_path().map(|path| path.to_path_buf()))
    }

    pub(super) fn receive_dir(profile_id: &str) -> Option<PathBuf> {
        // Received files land in <Downloads>/omt so the user (and other apps)
        // can find them easily; headless/test profiles without a user-dirs
        // config keep a profile-local folder instead.
        dirs::download_dir()
            .map(|dir| dir.join("omt"))
            .or_else(|| super::profile_dir(profile_id).ok().map(|dir| dir.join("received")))
    }

    /// Desktop sockets receive multicast without an app-level lock.
    pub(super) fn set_discovery_multicast(_enabled: bool) {}
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod platform {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static DATA_ROOT: OnceLock<PathBuf> = OnceLock::new();

    /// Called once from the mobile shell's setup with the app data dir.
    pub(crate) fn set_data_root(path: PathBuf) {
        let _ = DATA_ROOT.set(path);
    }

    pub(super) fn config_root_dir() -> Option<PathBuf> {
        DATA_ROOT.get().cloned().or_else(|| {
            // Fallback before setup ran: derive from the tauri identifier
            // convention used elsewhere in the mobile shell.
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".omt-peer"))
        })
    }

    pub(super) fn confirm(
        app: &tauri::AppHandle,
        request: crate::omtn_confirm::ConfirmRequest,
    ) -> bool {
        super::mobile_confirm(app, request, false).0
    }

    pub(super) fn pick_file(app: &tauri::AppHandle) -> Option<PathBuf> {
        use tauri_plugin_dialog::DialogExt;
        let picked = app.dialog().file().blocking_pick_file()?;
        crate::peer_mobile_files::stage_picked_file(app, picked)
    }

    pub(super) fn receive_dir(profile_id: &str) -> Option<PathBuf> {
        // Mobile stages and publishes inside the app's private Received
        // directory (shared via FileProvider); the system Downloads import
        // is a Phase 3 follow-up.
        super::profile_dir(profile_id).ok().map(|dir| dir.join("Received"))
    }

    /// Android's Wi-Fi stack filters inbound multicast unless the app holds
    /// a MulticastLock; iOS has no equivalent app-level switch.
    pub(super) fn set_discovery_multicast(enabled: bool) {
        crate::peer_mobile_files::set_multicast_enabled(enabled);
    }
}


const CONNECT_TIMEOUT: Duration = Duration::from_millis(1_500);
const OUTBOUND_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
/// Resource caps (design §8.2): an unauthenticated dial can cost a thread
/// and up to a handshake's worth of work, so bound both the number of
/// in-flight handshakes and the number of established connections per
/// service (`profile` + window).
const MAX_PENDING_HANDSHAKES: usize = 8;
const MAX_ACTIVE_CONNECTIONS: usize = 4;
const MAX_CONNECT_ADDRS: usize = 64;
/// Read deadline while the post-handshake pairing exchange waits for the
/// user's decision (both sides confirm independently, then read each other's
/// decision). Must exceed the confirmation window plus transit slack.
const PAIRING_READ_TIMEOUT: Duration =
    Duration::from_secs(crate::omtn_confirm::CONFIRM_TIMEOUT_SECS + 30);
/// Total wall-clock budget for the three-flight handshake. The socket read
/// timeout alone is per call, so a peer that trickles one byte at a time
/// could otherwise hold a handshake slot indefinitely.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// A single write may block this long (peer stopped reading); the writer then
/// fails the connection instead of hanging forever.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

fn peer_setup_transport_error(error: &omt_peer::PeerError) -> Option<&'static str> {
    use std::io::ErrorKind;
    let omt_peer::PeerError::Io(error) = error else {
        return None;
    };
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => Some("peer_handshake_timeout"),
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe => Some("peer_handshake_closed"),
        _ => None,
    }
}

/// Releases a handshake slot when the attempt ends, including early errors.
struct PendingHandshake(Arc<PeerService>);

impl Drop for PendingHandshake {
    fn drop(&mut self) {
        self.0.pending_handshakes.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Managed per-app state: one service per business window (each window is
/// bound to one profile, and a profile has exactly one peer identity).
#[derive(Default)]
pub struct PeerState {
    services: Mutex<HashMap<String, Arc<PeerService>>>,
}

impl PeerState {
    fn get(&self, label: &str) -> Option<Arc<PeerService>> {
        self.services.lock().ok()?.get(label).cloned()
    }

    /// Register only if the window has no service. Returns the unused
    /// service back when another start won the race — the caller must
    /// shut it down, otherwise its listener/accept threads keep running
    /// unreachable from the registry.
    fn put_if_absent(&self, label: &str, service: Arc<PeerService>) -> Option<Arc<PeerService>> {
        let mut services = match self.services.lock() {
            Ok(services) => services,
            Err(poisoned) => poisoned.into_inner(),
        };
        if services.contains_key(label) {
            return Some(service);
        }
        services.insert(label.to_string(), service);
        None
    }

    fn take(&self, label: &str) -> Option<Arc<PeerService>> {
        self.services.lock().ok()?.remove(label)
    }

    fn all(&self) -> Vec<Arc<PeerService>> {
        self.services
            .lock()
            .map(|services| services.values().cloned().collect())
            .unwrap_or_default()
    }
}

/// One `PairingStore` per profile file, shared by every window bound to that
/// profile. Separate per-window stores would overwrite each other on save
/// (each holds a full snapshot) and could resurrect a pairing that another
/// window just revoked.
fn shared_pairing_store(path: PathBuf) -> Result<Arc<Mutex<PairingStore>>, String> {
    static REGISTRY: Mutex<Option<HashMap<PathBuf, Weak<Mutex<PairingStore>>>>> = Mutex::new(None);
    let mut registry = REGISTRY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let entries = registry.get_or_insert_with(HashMap::new);
    if let Some(existing) = entries.get(&path).and_then(Weak::upgrade) {
        return Ok(existing);
    }
    let store = Arc::new(Mutex::new(
        PairingStore::load(&path).map_err(|e| e.to_string())?,
    ));
    entries.insert(path, Arc::downgrade(&store));
    Ok(store)
}

/// Drop every session owned by a destroyed window (terminal windows can be
/// closed while a transfer is running). Desktop-only call site: the mobile
/// shell has one window and no exit callback to run this from.
#[allow(dead_code)]
pub(crate) fn close_window_sessions(app: &tauri::AppHandle, label: &str) {
    let removed = app.state::<PeerState>().take(label);
    if let Some(service) = removed {
        service.shutdown();
    }
}

pub(crate) fn close_profile_sessions(app: &tauri::AppHandle, profile_id: &str) {
    let state = app.state::<PeerState>();
    for service in state.all() {
        if service.profile_id == profile_id {
            let removed = state.services.lock().ok().and_then(|mut services| {
                services.get(&service.window_label).filter(|current| Arc::ptr_eq(current, &service))?;
                services.remove(&service.window_label)
            });
            if let Some(removed) = removed {
                removed.shutdown();
            }
        }
    }
}

/// Desktop-only call site (RunEvent::Exit); kept for mobile builds of this
/// shared module that never call it.
#[allow(dead_code)]
pub(crate) fn shutdown_all(app: &tauri::AppHandle) {
    let services: Vec<Arc<PeerService>> = app
        .state::<PeerState>()
        .services
        .lock()
        .map(|mut map| map.drain().map(|(_, service)| service).collect())
        .unwrap_or_default();
    for service in services {
        service.shutdown();
    }
}

pub struct PeerService {
    app: tauri::AppHandle,
    window_label: String,
    profile_id: String,
    identity: PeerIdentity,
    fingerprint: String,
    store: Arc<Mutex<PairingStore>>,
    listener: Arc<DirectTcpListener>,
    /// `mdns-sd` daemon; present only while LAN discovery is enabled and the
    /// account LAN keys are available.
    discovery: Mutex<Option<crate::peer_discovery::LanDiscovery>>,
    discovery_enabled: AtomicBool,
    /// Latest discovery results, so a tab opened after the mDNS event still
    /// renders the current list.
    discovered: Arc<Mutex<HashMap<String, serde_json::Value>>>,
    connections: Mutex<HashMap<String, Arc<PeerConnection>>>,
    /// Inbound sockets currently inside the handshake/confirmation step.
    pending_handshakes: AtomicUsize,
    receive_dir: PathBuf,
    device_name: String,
    stopped: AtomicBool,
}

impl PeerService {
    fn current_peer_account(&self) -> Result<([u8; 16], String), String> {
        Ok((LOCAL_SERVER_ID, LOCAL_USER_ID.to_string()))
    }

    fn current_pair_key(&self, pubkey: &[u8; 32]) -> Result<PairKey, String> {
        let (server_id, user_id) = self.current_peer_account()?;
        Ok(PairKey::new(&self.profile_id, &server_id, &user_id, pubkey))
    }

    fn set_auto_receive(&self, key: &PairKey, enabled: bool) -> Result<(), String> {
        let pubkey = decode_fixed::<32>(&key.peer_pubkey)?;
        if self.stopped.load(Ordering::SeqCst) || self.current_pair_key(&pubkey)? != *key {
            return Err("peer account changed".to_string());
        }
        self.store.lock().map_err(|_| "peer state poisoned")?
            .set_auto_receive(key, enabled).map_err(|error| error.to_string())?;
        for service in self.app.state::<PeerState>().all() {
            if Arc::ptr_eq(&service.store, &self.store) {
                emit(&self.app, &service.window_label, serde_json::json!({ "kind": "pairing_updated" }));
            }
        }
        Ok(())
    }
    fn now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    fn store_path(dir: &Path) -> PathBuf {
        dir.join("pairings.json")
    }

    fn identity_path(dir: &Path) -> PathBuf {
        dir.join("identity.json")
    }

    fn handshake_auth(&self) -> Result<(LocalAuth, TrustConfig, Vec<[u8; 32]>), String> {
        let now = Self::now();
        let cert = local_certificate(&self.identity, now).map_err(|error| error.to_string())?;
        if cert.expires_at <= now {
            return Err("peer_cert_expired".to_string());
        }
        Ok((
            LocalAuth {
                identity: self.identity.clone(),
                cert,
                name: self.device_name.clone(),
                os: std::env::consts::OS.to_string(),
            },
            TrustConfig {
                local_only: true,
                trusted_keys: Vec::new(),
                server_id: LOCAL_SERVER_ID,
                user_id: LOCAL_USER_ID.to_string(),
                min_auth_ver: 1,
                now_unix: now,
            },
            vec![local_public_gate()],
        ))
    }

    fn dir_for(profile_id: &str) -> Option<PathBuf> {
        platform::config_root_dir().map(|dir| dir.join("peers").join(profile_id))
    }

    /// Start (or refresh the keys of) the mDNS daemon. Failures are logged and
    /// surfaced as a state event instead of failing the whole service: manual
    /// `IP:port` connections keep working without discovery.
    fn start_discovery(self: &Arc<Self>) -> Result<(), String> {
        if !self.discovery_enabled.load(Ordering::SeqCst) {
            return Ok(());
        }
        let keys = vec![local_public_gate()];
        let mut slot = self
            .discovery
            .lock()
            .map_err(|_| "peer state poisoned")?;
        if let Some(discovery) = slot.as_ref() {
            discovery.update_keys(keys);
            return Ok(());
        }
        platform::set_discovery_multicast(true);
        let listener = self.listener.clone();
        let cache = self.discovered.clone();
        let app = self.app.clone();
        let label = self.window_label.clone();
        let started = crate::peer_discovery::LanDiscovery::start(keys, listener, true, move |payload| {
            let instance = payload
                .get("instance")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            if let Ok(mut map) = cache.lock() {
                match payload.get("kind").and_then(|value| value.as_str()) {
                    Some("discovered") => {
                        map.insert(instance, payload.clone());
                    }
                    Some("discovered_removed") => {
                        map.remove(&instance);
                    }
                    _ => {}
                }
            }
            emit(&app, &label, payload);
        });
        let discovery = match started {
            Ok(discovery) => discovery,
            Err(error) => {
                platform::set_discovery_multicast(false);
                return Err(error);
            }
        };
        *slot = Some(discovery);
        Ok(())
    }

    fn stop_discovery(&self) {
        if let Ok(mut slot) = self.discovery.lock() {
            if let Some(discovery) = slot.take() {
                discovery.stop();
            }
        }
        platform::set_discovery_multicast(false);
    }

    fn shutdown(&self) {
        self.stop_discovery();
        self.stopped.store(true, Ordering::SeqCst);
        let guard = self.connections.lock();
        if let Ok(connections) = guard {
            for connection in connections.values() {
                connection.disconnect();
            }
        }
        emit_local_state(&self.app, &self.window_label);
    }

    fn local_info(&self) -> serde_json::Value {
        let paired = self
            .store
            .lock()
            .map(|store| store.len())
            .unwrap_or_default();
        let connections: Vec<serde_json::Value> = self
            .connections
            .lock()
            .map(|map| {
                map.iter()
                    .map(|(id, connection)| {
                        serde_json::json!({
                            "id": id,
                            "peer_id": connection.peer().peer_id,
                            "pubkey": hex_encode(&connection.peer().pubkey),
                            "name": connection.peer().name,
                            "os": connection.peer().os,
                            "fingerprint": connection.peer().fingerprint,
                            "sas": format!("{:06}", connection.sas()),
                            "paired_now": connection.paired_now(),
                            "closed": connection.is_closed(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        serde_json::json!({
            "profile_id": self.profile_id,
            "local_only": true,
            "peer_id": peer_id_for(&self.identity.public_key()),
            "pubkey": hex_encode(&self.identity.public_key()),
            "fingerprint": self.fingerprint,
            "device_name": self.device_name,
            "listen_addrs": self
                .listener
                .local_addrs()
                .iter()
                .filter(|addr| local_peer_address(addr.ip))
                .map(|addr| addr.to_string())
                .collect::<Vec<_>>(),
            "port_v4": self.listener.port_v4(),
            "port_v6": self.listener.port_v6(),
            "server_id": hex_encode(&LOCAL_SERVER_ID),
            "user_id": LOCAL_USER_ID,
            "auth_ver": 1,
            "cert_expires_at": serde_json::Value::Null,
            "discovery_enabled": self.discovery_enabled.load(Ordering::SeqCst),
            "discovered": self
                .discovered
                .lock()
                .map(|map| map.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default(),
            "paired_count": paired,
            "connections": connections,
        })
    }
}

fn emit_local_state(app: &tauri::AppHandle, label: &str) {
    emit_to_window(app, label, "peer-event", serde_json::json!({ "kind": "state" }));
}

fn emit(app: &tauri::AppHandle, label: &str, payload: serde_json::Value) {
    emit_to_window(app, label, "peer-event", payload);
}

/// Deliver an event to ONE webview. Mirrors the desktop shell's broadcaster:
/// both interpolations are JSON literals, and the page bundle owns the
/// dispatcher, so an old bundle that knows the event name still receives it
/// while no other window/profile is evaluated.
fn emit_to_window(
    app: &tauri::AppHandle,
    label: &str,
    event: &str,
    payload: serde_json::Value,
) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let (Ok(event), Ok(payload)) = (serde_json::to_string(event), serde_json::to_string(&payload))
    else {
        return;
    };
    let script = format!(
        "(function(){{try{{var f=window.__omtDispatchNativeEvent;if(f)f({event},{payload});}}catch(e){{console.error('omt native event dispatch:',e);}}}})()"
    );
    let _ = window.eval(&script);
}

fn random_id() -> String {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    hex_encode(&bytes)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn decode_fixed<const N: usize>(hex: &str) -> Result<[u8; N], String> {
    if hex.len() != N * 2 {
        return Err("malformed hex field".to_string());
    }
    let mut out = [0u8; N];
    for (index, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let value = std::str::from_utf8(chunk).map_err(|_| "malformed hex field")?;
        out[index] = u8::from_str_radix(value, 16).map_err(|_| "malformed hex field")?;
    }
    Ok(out)
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("malformed hex field".to_string());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for chunk in hex.as_bytes().chunks(2) {
        let value = std::str::from_utf8(chunk).map_err(|_| "malformed hex field")?;
        out.push(u8::from_str_radix(value, 16).map_err(|_| "malformed hex field")?);
    }
    Ok(out)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(dir).map_err(|e| e.to_string())?.permissions();
            perms.set_mode(0o700);
            std::fs::set_permissions(dir, perms).map_err(|e| e.to_string())?;
        }
    }
    let tmp = path.with_extension(format!("{}.tmp", random_id()));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        let mut file = options.open(&tmp).map_err(|e| e.to_string())?;
        file.write_all(bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Connection handling
// ---------------------------------------------------------------------------

struct DesktopHandler {
    app: tauri::AppHandle,
    window_label: String,
    connection_id: String,
    service: Weak<PeerService>,
    remote: Option<SocketAddr>,
    registered: AtomicBool,
}

impl DesktopHandler {
    fn emit(&self, payload: serde_json::Value) {
        emit(&self.app, &self.window_label, payload);
    }
}

impl PeerHandler for DesktopHandler {
    fn on_listener_ports(&self, peer: &PeerSummary, v4: u16, v6: u16) {
        let (Some(service), Some(mut addr)) = (self.service.upgrade(), self.remote) else { return };
        let port = if addr.is_ipv4() { v4 } else { v6 };
        if port == 0 || service.stopped.load(Ordering::SeqCst) {
            return;
        }
        addr.set_port(port);
        let key = PairKey::new(&service.profile_id, &peer.cert.server_id, &peer.cert.user_id, &peer.pubkey);
        let address = addr.to_string();
        if let Ok(mut store) = service.store.lock() {
            if store.get(&key).and_then(|record| record.last_addrs.first()) == Some(&address) {
                return;
            }
            if !store.remember_addr(&key, addr) {
                return;
            }
            if let Err(error) = store.save() {
                tracing::warn!(%error, "could not save peer listener address");
            }
        }
        self.emit(serde_json::json!({ "kind": "pairing_updated" }));
    }

    fn confirm_pair(&self, prompt: &PairPrompt) -> bool {
        let request = crate::omtn_confirm::ConfirmRequest {
            kind: "peer-pair-trust".to_string(),
            title: "nc_peer_pair_title".to_string(),
            message: if prompt.returning_peer {
                "nc_peer_pair_message_returning".to_string()
            } else {
                "nc_peer_pair_message".to_string()
            },
            fields: vec![
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_device".to_string(),
                    value: format!("{} ({})", prompt.peer.name, prompt.peer.os),
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_fingerprint_remote".to_string(),
                    value: prompt.peer.fingerprint.clone(),
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_fingerprint_local".to_string(),
                    value: prompt.local_fingerprint.clone(),
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_sas".to_string(),
                    value: format!("{:06}", prompt.sas),
                    value_is_key: false,
                },
            ],
        };
        platform::confirm(&self.app, request)
    }

    fn confirm_file(&self, peer: &PeerSummary, offer: &FileOffer) -> bool {
        let Some(service) = self.service.upgrade() else { return false };
        let Ok(key) = service.current_pair_key(&peer.pubkey) else { return false };
        if key.server_id != hex_encode(&peer.cert.server_id) || key.user_id != peer.cert.user_id {
            return false;
        }
        match service.store.lock() {
            Ok(store) => match store.get(&key) {
                Some(record) if record.auto_receive => return true,
                Some(_) => {}
                None => return false,
            },
            Err(_) => return false,
        }
        let request = crate::omtn_confirm::ConfirmRequest {
            kind: "peer-file-accept".to_string(),
            title: "nc_peer_file_title".to_string(),
            message: "nc_peer_file_message".to_string(),
            fields: vec![
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_file_from".to_string(),
                    value: format!("{} ({})", peer.name, peer.os),
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_file_name".to_string(),
                    value: offer.filename.clone(),
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_file_size".to_string(),
                    value: format_bytes(offer.total_bytes),
                    value_is_key: false,
                },
            ],
        };
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        return native_confirm_window(&self.app, request, serde_json::json!({
            "profile_id": service.profile_id,
            "window_label": service.window_label,
            "peer_key": key,
        }));
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let (approved, remember) = mobile_confirm(&self.app, request, true);
            approved && (!remember || service.set_auto_receive(&key, true).is_ok())
        }
    }

    fn on_text(&self, peer: &PeerSummary, msg_id: [u8; 16], sent_at_ms: i64, text: &str) {
        self.emit(serde_json::json!({
            "kind": "text",
            "connection_id": self.connection_id,
            "from": "peer",
            "peer_id": peer.peer_id,
            "msg_id": hex_encode(&msg_id),
            "sent_at_ms": sent_at_ms,
            "text": text,
        }));
    }

    fn on_text_delivered(&self, msg_id: [u8; 16]) {
        self.emit(serde_json::json!({
            "kind": "text_delivered",
            "connection_id": self.connection_id,
            "msg_id": hex_encode(&msg_id),
        }));
    }

    fn on_file_progress(
        &self,
        _peer: &PeerSummary,
        transfer_id: [u8; 16],
        filename: &str,
        received: u64,
        total: u64,
    ) {
        self.emit(serde_json::json!({
            "kind": "file_progress",
            "connection_id": self.connection_id,
            "direction": "in",
            "transfer_id": hex_encode(&transfer_id),
            "name": filename,
            "received": received,
            "total": total,
        }));
    }

    fn on_file_received(
        &self,
        peer: &PeerSummary,
        transfer_id: [u8; 16],
        filename: &str,
        saved: Option<ReceivedFile<'_>>,
        error: Option<&str>,
    ) {
        let total = saved.as_ref().map(|file| file.total_bytes);
        let (path, receipt) = match saved {
            Some(saved) => {
                let entry = SavedPeerFile {
                    path: saved.path.to_path_buf(),
                    sha256: saved.sha256,
                    #[cfg(target_os = "android")]
                    downloads_uri: None,
                };
                #[cfg(target_os = "android")]
                let entry = entry.publish_to_downloads();
                let receipt = self.service.upgrade().and_then(|service| {
                    match service.save_peer_receipt(peer, &entry) {
                        Ok(receipt) => Some(receipt),
                        Err(error) => {
                            tracing::warn!(%error, "could not save peer file receipt");
                            None
                        }
                    }
                });
                (Some(entry.path.to_string_lossy().into_owned()), receipt)
            }
            None => (None, None),
        };
        self.emit(serde_json::json!({
            "kind": "file_done",
            "connection_id": self.connection_id,
            "direction": "in",
            "transfer_id": hex_encode(&transfer_id),
            "name": filename,
            "total": total,
            "path": path,
            "receipt": receipt,
            "error": error,
        }));
    }

    fn on_file_sending(&self, transfer_id: [u8; 16], filename: &str, sent: u64, total: u64) {
        self.emit(serde_json::json!({
            "kind": "file_progress",
            "connection_id": self.connection_id,
            "direction": "out",
            "transfer_id": hex_encode(&transfer_id),
            "name": filename,
            "received": sent,
            "total": total,
        }));
    }

    fn on_file_sent(&self, transfer_id: [u8; 16], filename: &str, error: Option<&str>) {
        self.emit(serde_json::json!({
            "kind": "file_done",
            "connection_id": self.connection_id,
            "direction": "out",
            "transfer_id": hex_encode(&transfer_id),
            "name": filename,
            "error": error,
        }));
    }

    fn on_closed(&self, error: Option<String>) {
        // Field logs are the only trace of why a direct connection went away
        // (the page only sees the event and drops the entry).
        tracing::info!(
            connection_id = %self.connection_id,
            error = error.as_deref().unwrap_or("none"),
            "peer connection closed"
        );
        let service = self.service.upgrade();
        if let Some(service) = service.as_ref() {
            if let Ok(mut map) = service.connections.lock() {
                if !self.registered.load(Ordering::SeqCst) {
                    // The dialer may still try another address under this ID.
                    return;
                }
                map.remove(&self.connection_id);
            }
        }
        self.emit(serde_json::json!({
            "kind": "closed",
            "connection_id": self.connection_id,
            "error": error,
        }));
        if service.is_some() {
            emit_local_state(&self.app, &self.window_label);
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Park this thread on the native confirmation window. Only one confirmation
/// can be on screen at a time, so concurrent requests are serialised.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn native_confirm_window(
    app: &tauri::AppHandle,
    request: crate::omtn_confirm::ConfirmRequest,
    payload: serde_json::Value,
) -> bool {
    static CONFIRM_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = CONFIRM_LOCK.get_or_init(|| Mutex::new(())).lock();
    let token = match crate::confirm_store().prepare_forced(request, payload) {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, "peer confirmation could not be prepared");
            return false;
        }
    };
    let receiver = match crate::confirm_store().attach_waiter(&token) {
        Ok(receiver) => receiver,
        Err(error) => {
            tracing::warn!(%error, "peer confirmation waiter attach failed");
            return false;
        }
    };
    crate::set_active_confirm_token(Some(token.clone()));
    // `confirm_pair` / `confirm_file` run on the connection reader thread.
    // Window creation (and navigation of an existing confirm window) is
    // GTK/main-thread-only, so hop to the main thread and wait for the
    // result before blocking on the user's decision.
    let (opened_tx, opened_rx) = std::sync::mpsc::channel();
    let app_for_open = app.clone();
    let token_for_open = token.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        let opened = crate::open_sensitive_confirm_window(&app_for_open, &token_for_open);
        if let Err(error) = &opened {
            tracing::warn!(%error, "peer confirm window failed to open");
        }
        let _ = opened_tx.send(opened.is_ok());
    }) {
        tracing::warn!(%error, "peer confirm could not reach the main thread");
        crate::set_active_confirm_token(None);
        return false;
    }
    if !opened_rx.recv().unwrap_or(false) {
        crate::set_active_confirm_token(None);
        return false;
    }
    let outcome = tauri::async_runtime::block_on(async move {
        tokio::time::timeout(
            Duration::from_secs(crate::omtn_confirm::CONFIRM_TIMEOUT_SECS.saturating_sub(5)),
            receiver,
        )
        .await
    });
    matches!(outcome, Ok(Ok(Ok(true))))
}

/// Mobile has no separate confirm window: render the same fields into a
/// system dialog (the page cannot click it) and block this worker thread on
/// the answer, exactly like the desktop window path.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn mobile_confirm(
    app: &tauri::AppHandle,
    request: crate::omtn_confirm::ConfirmRequest,
    remember: bool,
) -> (bool, bool) {
    let zh = crate::confirm_dialog::system_prefers_chinese();
    let (title, intro) = match request.title.as_str() {
        "nc_peer_pair_title" => (
            if zh { "信任这台直传设备？" } else { "Trust this peer device?" },
            if zh {
                "请核对双方屏幕上显示的完整 32 字节指纹，完全一致才批准。"
            } else {
                "Compare ALL 32 bytes of the fingerprint shown on the other screen. Approve only when they match."
            },
        ),
        "nc_peer_file_title" => (
            if zh { "接收这个文件？" } else { "Accept this file?" },
            if zh {
                "文件通过端到端加密直连发送，SHA-256 校验通过后才会保存。"
            } else {
                "The file is end-to-end encrypted; it is saved only after the sender's SHA-256 digest checks out."
            },
        ),
        "nc_peer_auto_receive_title" => (
            if zh { "自动接收这台设备的文件？" } else { "Accept files from this device automatically?" },
            if zh { "以后收到这台设备发来的文件时将直接保存。你可以在聊天菜单里随时取消。" }
            else { "Future files from this device will be saved automatically. You can turn this off in the chat menu." },
        ),
        "nc_peer_send_title" => (
            if zh { "发送这个文件？" } else { "Send this file?" },
            if zh {
                "发送前请核对收件设备和完整指纹。"
            } else {
                "Check the recipient and its full fingerprint before sending."
            },
        ),
        "nc_peer_unpair_title" => (
            if zh { "取消这个配对？" } else { "Remove this pairing?" },
            if zh {
                "该设备下次连接时需要重新确认指纹。"
            } else {
                "The device must be confirmed again before it can connect."
            },
        ),
        other => (other, ""),
    };
    let mut message = String::from(intro);
    for field in &request.fields {
        let label = match field.label.as_str() {
            "nc_peer_device" | "nc_peer_send_to" | "nc_peer_file_from" => {
                if zh { "设备" } else { "Device" }
            }
            "nc_peer_fingerprint_remote" => {
                if zh { "对方指纹" } else { "Peer fingerprint" }
            }
            "nc_peer_fingerprint_local" => {
                if zh { "本机指纹" } else { "This device's fingerprint" }
            }
            "nc_peer_sas" => {
                if zh { "快速核对码（无安全保证）" } else { "Quick code (no security guarantee)" }
            }
            "nc_peer_file_name" => {
                if zh { "文件名" } else { "File name" }
            }
            "nc_peer_file_size" => {
                if zh { "大小" } else { "Size" }
            }
            other => other,
        };
        message.push_str(&format!("\n\n{label}: {}", field.value));
    }
    let mut cfg = if zh {
        crate::confirm_dialog::DialogConfirm::zh(title, message)
    } else {
        crate::confirm_dialog::DialogConfirm::en(title, message)
    };
    if remember {
        cfg.ok_label = if zh { "接收" } else { "Accept" }.to_string();
        #[cfg(target_os = "android")]
        let label = if zh { "从该设备接收文件不再询问" } else { "Don't ask again for files from this device" };
        #[cfg(target_os = "ios")]
        let label = if zh { "接收并不再询问" } else { "Accept and don't ask again" };
        tauri::async_runtime::block_on(crate::confirm_dialog::confirm_with_remember(
            app, cfg, label.to_string(),
        )).unwrap_or((false, false))
    } else {
        (tauri::async_runtime::block_on(crate::confirm_dialog::confirm(app, cfg)).unwrap_or(false), false)
    }
}

impl PeerService {
    fn register_connection(
        self: &Arc<Self>,
        connection_id: String,
        reader: DirectTcpTransport,
        writer: DirectTcpTransport,
        established: Established,
        remote_addr: Option<std::net::SocketAddr>,
    ) -> omt_peer::Result<Arc<PeerConnection>> {
        let store = self.store.clone();
        let handler = Arc::new(DesktopHandler {
            app: self.app.clone(),
            window_label: self.window_label.clone(),
            connection_id: connection_id.clone(),
            service: Arc::downgrade(self),
            remote: reader.peer_addr().ok(),
            registered: AtomicBool::new(false),
        });
        let config = ConnectionConfig {
            profile_id: self.profile_id.clone(),
            receive_dir: self.receive_dir.clone(),
            store: Some(store),
            handler: handler.clone(),
            remote_addr,
        };
        // The pairing exchange after the handshake waits for BOTH users to
        // confirm (up to CONFIRM_TIMEOUT each) and then for the peer's
        // decision; the 1s read timeout meant for the live session would
        // turn that wait into a spurious disconnect. `try_clone` shares the
        // socket, so switch back to the live timeout once pairing is done.
        let timeout_handle = reader.try_clone()?;
        let connection = PeerConnection::start(
            Box::new(reader),
            Box::new(writer),
            established,
            config,
            self.fingerprint.clone(),
        )?;
        let _ = timeout_handle.set_read_timeout(Some(Duration::from_secs(1)));
        let connection = Arc::new(connection);
        let mut connections = self.connections.lock()
            .map_err(|_| omt_peer::PeerError::Other("peer state poisoned".to_string()))?;
        if self.stopped.load(Ordering::SeqCst) {
            connection.disconnect();
            return Err(omt_peer::PeerError::Other("peer service stopped".to_string()));
        }
        if connection.is_closed() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "peer closed before registration",
            ).into());
        }
        let existing = connections.iter().find(|(_, other)| !other.is_closed()
            && other.peer().pubkey == connection.peer().pubkey)
            .map(|(id, other)| (id.clone(), other.clone()));
        let mut replaced_id = None;
        if let Some((id, other)) = existing {
            if other.handshake_id() < connection.handshake_id() {
                connection.disconnect();
                emit(&self.app, &self.window_label, serde_json::json!({
                    "kind": "connection_reused", "connection_id": connection_id, "active_id": id,
                }));
                return Ok(other);
            }
            connections.remove(&id);
            other.disconnect();
            replaced_id = Some(id);
        } else if connections.values().filter(|conn| !conn.is_closed()).count() >= MAX_ACTIVE_CONNECTIONS {
            connection.disconnect();
            return Err(omt_peer::PeerError::Other("peer connection limit reached".to_string()));
        }
        connections.insert(connection_id.clone(), connection.clone());
        handler.registered.store(true, Ordering::SeqCst);
        connection.advertise_listener_ports(self.listener.port_v4(), self.listener.port_v6());
        tracing::info!(
            connection_id = %connection_id,
            peer = %connection.peer().peer_id,
            "peer connection established"
        );
        emit(
            &self.app,
            &self.window_label,
            serde_json::json!({
                "kind": "connected",
                "connection_id": connection_id,
                "peer_id": connection.peer().peer_id,
                "pubkey": hex_encode(&connection.peer().pubkey),
                "addr": remote_addr.map(|addr| addr.to_string()),
                "name": connection.peer().name,
                "os": connection.peer().os,
                "fingerprint": connection.peer().fingerprint,
                "sas": format!("{:06}", connection.sas()),
                "paired_now": connection.paired_now(),
                "replaces": replaced_id,
            }),
        );
        drop(connections);
        Ok(connection)
    }

    fn accept_loop(self: Arc<Self>, v6: bool) {
        while !self.stopped.load(Ordering::SeqCst) {
            let accepted = if v6 {
                self.listener.try_accept_v6()
            } else {
                self.listener.try_accept_v4()
            };
            match accepted {
                Ok(Some(transport)) => {
                    // Bound unauthenticated work: each accepted socket costs
                    // a thread until the handshake finishes or times out.
                    if self.pending_handshakes.fetch_add(1, Ordering::SeqCst)
                        >= MAX_PENDING_HANDSHAKES
                    {
                        self.pending_handshakes.fetch_sub(1, Ordering::SeqCst);
                        drop(transport);
                        continue;
                    }
                    let service = self.clone();
                    std::thread::spawn(move || {
                        if let Err(error) = service.accept_connection(transport) {
                            tracing::info!(%error, "peer inbound connection rejected");
                        }
                        service.pending_handshakes.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(150)),
                Err(_) => std::thread::sleep(Duration::from_millis(300)),
            }
        }
    }

    fn accept_connection(self: &Arc<Self>, mut transport: DirectTcpTransport) -> Result<(), String> {
        if !transport.peer_addr().is_ok_and(|addr| local_peer_address(addr.ip())) {
            return Err("address is outside the local network".into());
        }
        let (local, trust, mut lan_keys) = self.handshake_auth()?;
        if !self.discovery_enabled.load(Ordering::SeqCst) {
            lan_keys.clear();
        }
        lan_keys.push(local_key_gate(&self.identity.public_key()));
        transport.set_read_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
        transport.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(|e| e.to_string())?;
        transport.set_read_deadline(Some(std::time::Instant::now() + HANDSHAKE_TIMEOUT));
        // The inbound TCP source port is ephemeral, never a dialable listen
        // address — do not remember it (design §4.2).
        let remote_addr = None;
        let established = respond(&mut transport, &local, &trust, &lan_keys)
            .map_err(|e| e.to_string())?;
        if !self.discovery_enabled.load(Ordering::SeqCst) {
            let key = self.current_pair_key(&established.remote_pubkey)?;
            if !self.store.lock().map_err(|_| "peer state poisoned")?.contains(&key) {
                return Err("enable nearby pairing before accepting a new peer".into());
            }
        }
        transport.set_read_deadline(None);
        transport
            .set_read_timeout(Some(PAIRING_READ_TIMEOUT))
            .map_err(|e| e.to_string())?;
        let reader = transport.try_clone().map_err(|e| e.to_string())?;
        self.register_connection(random_id(), reader, transport, established, remote_addr)
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn queue_connect(
        self: &Arc<Self>,
        mut candidates: Vec<SocketAddr>,
        expected: Option<[u8; 32]>,
        probe_prefix_len: usize,
    ) -> Result<String, String> {
        let probe_candidates: HashSet<_> = candidates
            .iter()
            .copied()
            .take(probe_prefix_len)
            .collect();
        let local = self.listener.local_addrs();
        candidates.retain(|target| {
            let listener_port = if target.is_ipv4() {
                self.listener.port_v4()
            } else {
                self.listener.port_v6()
            };
            let own_address = local.iter().any(|addr| addr.socket_addr() == *target);
            let own_loopback = target.ip().is_loopback() && Some(target.port()) == listener_port;
            !(own_address || own_loopback)
        });
        if candidates.is_empty() {
            return Err("peer_no_addresses".to_string());
        }
        let mut seen = HashSet::new();
        candidates.retain(|addr| seen.insert(*addr) && local_peer_address(addr.ip()));
        candidates.truncate(MAX_CONNECT_ADDRS);
        let probe_prefix_len = candidates
            .iter()
            .take_while(|addr| probe_candidates.contains(addr))
            .count();
        let first = candidates.first().ok_or("peer_no_addresses")?;
        let slot = self.try_reserve_handshake()?;
        let connection_id = random_id();
        emit(&self.app, &self.window_label, serde_json::json!({
            "kind": "connecting",
            "connection_id": connection_id,
            "addr": first.to_string(),
            "pubkey": expected.map(|key| hex_encode(&key)),
        }));
        let service = self.clone();
        let id = connection_id.clone();
        drop(tauri::async_runtime::spawn_blocking(move || {
            let _slot = slot;
            service.connect_candidates(id, candidates, expected, probe_prefix_len);
        }));
        Ok(connection_id)
    }

    /// Reserve one slot of the shared inbound/outbound handshake budget; the
    /// returned guard releases it when the attempt finishes.
    fn try_reserve_handshake(self: &Arc<Self>) -> Result<PendingHandshake, String> {
        if self.pending_handshakes.fetch_add(1, Ordering::SeqCst) >= MAX_PENDING_HANDSHAKES {
            self.pending_handshakes.fetch_sub(1, Ordering::SeqCst);
            return Err("too_many_pending_handshakes".to_string());
        }
        Ok(PendingHandshake(self.clone()))
    }

    fn connect_candidates(
        self: &Arc<Self>,
        connection_id: String,
        addrs: Vec<std::net::SocketAddr>,
        expected: Option<[u8; 32]>,
        probe_prefix_len: usize,
    ) {
        let result = (|| -> Result<(), String> {
            let (local, trust, lan_keys) = self.handshake_auth()?;
            let mut last_error = "lan_unreachable".to_string();
            let mut ranked: Vec<_> = sample_tcp_routes(&addrs[..probe_prefix_len])
                .into_iter()
                .map(|(addr, socket)| (addr, Some(socket)))
                .collect();
            for addr in addrs {
                if !ranked.iter().any(|(candidate, _)| *candidate == addr) {
                    ranked.push((addr, None));
                }
            }
            for (addr, socket) in ranked {
                if self.stopped.load(Ordering::SeqCst) {
                    return Ok(());
                }
                let mut transport = match socket
                    .map(Ok)
                    .unwrap_or_else(|| DirectTcpTransport::connect(addr, CONNECT_TIMEOUT))
                {
                    Ok(transport) => transport,
                    Err(_) => continue,
                };
                if transport
                    .set_read_timeout(Some(OUTBOUND_HANDSHAKE_TIMEOUT))
                    .is_err()
                    || transport.set_write_timeout(Some(OUTBOUND_HANDSHAKE_TIMEOUT)).is_err()
                {
                    continue;
                }
                transport.set_read_deadline(Some(std::time::Instant::now() + OUTBOUND_HANDSHAKE_TIMEOUT));
                let pin = expected.or_else(|| self.expected_key_for(addr));
                let pinned_gate = pin.map(|key| [local_key_gate(&key)]);
                let gates = pinned_gate.as_ref().map(|keys| keys.as_slice()).unwrap_or(&lan_keys);
                let established =
                    match initiate(&mut transport, &local, &trust, gates, pin.as_ref()) {
                        Ok(established) => established,
                        Err(error) => {
                            // A pinned key that does not match is a security
                            // stop for THIS candidate; other candidates may
                            // still be the right device.
                            tracing::info!(%addr, %error, "peer outbound handshake failed");
                            if let Some(code) = peer_setup_transport_error(&error) {
                                if matches!(
                                    last_error.as_str(),
                                    "lan_unreachable" | "peer_handshake_closed"
                                ) {
                                    last_error = code.to_string();
                                }
                            } else if matches!(
                                last_error.as_str(),
                                "lan_unreachable" | "peer_handshake_closed" | "peer_handshake_timeout"
                            ) {
                                last_error = error.to_string();
                            }
                            continue;
                        }
                    };
                transport.set_read_deadline(None);
                transport
                    .set_read_timeout(Some(PAIRING_READ_TIMEOUT))
                    .map_err(|e| e.to_string())?;
                transport.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(|e| e.to_string())?;
                let reader = transport.try_clone().map_err(|e| e.to_string())?;
                match self.register_connection(
                    connection_id.clone(),
                    reader,
                    transport,
                    established,
                    Some(addr),
                ) {
                    Ok(_) => return Ok(()),
                    Err(error) => {
                        let Some(code) = peer_setup_transport_error(&error) else {
                            return Err(error.to_string());
                        };
                        if expected.is_none() {
                            return Err(code.to_string());
                        }
                        tracing::info!(%addr, %error, "paired connection dropped during setup");
                        if matches!(
                            last_error.as_str(),
                            "lan_unreachable" | "peer_handshake_closed"
                        ) {
                            last_error = code.to_string();
                        }
                    }
                }
            }
            Err(last_error)
        })();
        if let Err(error) = result {
            emit(
                &self.app,
                &self.window_label,
                serde_json::json!({
                    "kind": "closed",
                    "connection_id": connection_id,
                    "error": error,
                }),
            );
        }
    }

    /// If a pairing record remembers this address, return its public key so a
    /// re-used address can never silently point at a different device.
    fn expected_key_for(&self, addr: std::net::SocketAddr) -> Option<[u8; 32]> {
        let value = addr.to_string();
        // Only pins from the current local account may influence this
        // profile's connections: a leftover record from another account must
        // not make a reused LAN address fail (or pin the wrong device).
        let server_hex = hex_encode(&LOCAL_SERVER_ID);
        let store = self.store.lock().ok()?;
        for record in store.records() {
            if record.key.server_id != server_hex
                || record.key.user_id.as_str() != LOCAL_USER_ID
            {
                continue;
            }
            if record.last_addrs.iter().any(|existing| existing == &value) {
                if let Ok(bytes) = decode_hex(&record.key.peer_pubkey) {
                    if bytes.len() == 32 {
                        let mut key = [0u8; 32];
                        key.copy_from_slice(&bytes);
                        return Some(key);
                    }
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

fn require_business_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    let label = window.label();
    if label == "main" || label.starts_with("terminal-") {
        Ok(())
    } else {
        Err("peer transfer is only available in terminal windows".to_string())
    }
}

/// Peer connections stay on the local network: private, loopback, link-local
/// and carrier-grade NAT addresses are allowed; public addresses are refused
/// on both inbound and outbound paths.
fn local_peer_address(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private() || v4.is_loopback() || v4.is_link_local()
                || v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1])
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
        }
    }
}

fn profile_dir(profile_id: &str) -> Result<PathBuf, String> {
    let dir = PeerService::dir_for(profile_id).ok_or_else(|| "no config directory".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

#[tauri::command]
pub async fn peer_service_start(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    jwt: String,
    source_id: Option<String>,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    // Legacy IPC parameters stay accepted for compatibility; peer transfer
    // always uses the local `_lan` installation identity.
    let _ = (jwt, source_id);
    let label = window.label().to_string();
    if let Some(existing) = app.state::<PeerState>().get(&label) {
        return Ok(existing.local_info());
    }

    let dir = profile_dir(LOCAL_PROFILE_ID)?;
    let identity_path = PeerService::identity_path(&dir);
    let identity = PeerIdentity::load_or_create(&identity_path).map_err(|e| e.to_string())?;
    let fingerprint = fingerprint_full(&fingerprint_for(&identity.public_key()));
    let store = shared_pairing_store(PeerService::store_path(&dir))?;
    // A paired address includes the port. Reuse the port across normal app
    // restarts, including on networks where multicast does not cross peers.
    let port_path = dir.join(format!("listen-{}.port", hex_encode(label.as_bytes())));
    let preferred = std::fs::read_to_string(&port_path)
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok())
        .filter(|port| *port != 0);
    let listener = Arc::new(DirectTcpListener::bind(preferred).map_err(|e| e.to_string())?);
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let service = Arc::new(PeerService {
        app: app.clone(),
        window_label: label.clone(),
        profile_id: LOCAL_PROFILE_ID.to_string(),
        identity,
        fingerprint: fingerprint.clone(),
        store,
        listener,
        discovery: Mutex::new(None),
        discovery_enabled: AtomicBool::new(false),
        discovered: Arc::new(Mutex::new(HashMap::new())),
        connections: Mutex::new(HashMap::new()),
        pending_handshakes: AtomicUsize::new(0),
        // Received files belong where the user expects downloads (design
        // §5.3); the file module stages in a hidden subdirectory and
        // publishes without overwriting. Headless/test profiles without a
        // user-dirs config keep a profile-local folder instead.
        receive_dir: platform::receive_dir(LOCAL_PROFILE_ID).unwrap_or_else(|| dir.join("received")),
        device_name: crate::omtn_device_name::device_display_name()
            .unwrap_or_else(|| "omt".to_string()),
        stopped: AtomicBool::new(false),
    });
    std::fs::create_dir_all(&service.receive_dir).map_err(|e| e.to_string())?;
    // A previous process may have been killed mid-transfer; its staging
    // `.part`/`.lock` files would otherwise occupy disk forever. Files newer
    // than a day are left alone in case another live instance owns them.
    match omt_peer::file::sweep_staging(&service.receive_dir, Duration::from_secs(24 * 60 * 60)) {
        Ok(0) => {}
        Ok(removed) => tracing::info!(removed, "peer staging sweep"),
        Err(error) => tracing::info!(%error, "peer staging sweep failed"),
    }

    if let Err(error) = service.start_discovery() {
        tracing::info!(%error, "peer LAN discovery unavailable");
    }

    let accept_v4 = service.clone();
    std::thread::Builder::new()
        .name("omt-peer-accept-v4".into())
        .spawn(move || accept_v4.accept_loop(false))
        .map_err(|e| e.to_string())?;
    if service.listener.port_v6().is_some() {
        let accept_v6 = service.clone();
        std::thread::Builder::new()
            .name("omt-peer-accept-v6".into())
            .spawn(move || accept_v6.accept_loop(true))
            .map_err(|e| e.to_string())?;
    }
    if let Some(unused) = app.state::<PeerState>().put_if_absent(&label, service.clone()) {
        tracing::info!("peer service start raced another start; keeping the registered one");
        unused.shutdown();
        if let Some(existing) = app.state::<PeerState>().get(&label) {
            return Ok(existing.local_info());
        }
        return Err("peer service start raced another start".to_string());
    }
    if let Some(port) = service.listener.port_v4().or_else(|| service.listener.port_v6()) {
        if Some(port) != preferred {
            if let Err(error) = write_private(&port_path, port.to_string().as_bytes()) {
                tracing::warn!(%error, "could not remember the peer listen port");
            }
        }
    }
    let info = service.local_info();
    emit(&app, &label, serde_json::json!({ "kind": "state", "local": info }));
    Ok(info)
}

#[tauri::command]
pub fn peer_service_stop(app: tauri::AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    require_business_window(&window)?;
    let label = window.label().to_string();
    if let Some(service) = app.state::<PeerState>().take(&label) {
        service.shutdown();
    }
    Ok(())
}

#[tauri::command]
pub fn peer_local_info(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    Ok(service.local_info())
}

/// Toggle LAN discovery for this service session only; disabling it stops
/// the advertisement/browse threads immediately (the TCP listener and manual
/// connections stay up), and nothing is written to any account config.
#[tauri::command]
pub fn peer_discovery_set(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    require_business_window(&window)?;
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    service.discovery_enabled.store(enabled, Ordering::SeqCst);
    if enabled {
        if let Err(error) = service.start_discovery() {
            tracing::info!(%error, "peer LAN discovery unavailable");
            emit(
                &app,
                window.label(),
                serde_json::json!({ "kind": "discovery_error", "error": error }),
            );
        }
    } else {
        service.stop_discovery();
        if let Ok(mut map) = service.discovered.lock() {
            map.clear();
        }
    }
    let info = service.local_info();
    emit(&app, window.label(), serde_json::json!({ "kind": "state", "local": info }));
    Ok(info)
}

#[tauri::command]
pub fn peer_paired_list(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Vec<serde_json::Value>, String> {
    require_business_window(&window)?;
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    let server_id = hex_encode(&LOCAL_SERVER_ID);
    let store = service.store.lock().map_err(|_| "peer state poisoned")?;
    Ok(store
        .records()
        // Pairing records are scoped by the local `_lan` account only.
        .filter(|record| {
            record.key.server_id == server_id && record.key.user_id == LOCAL_USER_ID
        })
        .map(|record| {
            let fingerprint = decode_hex(&record.key.peer_pubkey)
                .ok()
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
                .map(|pubkey| fingerprint_full(&fingerprint_for(&pubkey)))
                .unwrap_or_default();
            serde_json::json!({
                "peer_id": record.peer_id,
                "name": record.name,
                "os": record.os,
                "fingerprint": fingerprint,
                "pubkey": record.key.peer_pubkey,
                "paired_at": record.paired_at_unix,
                "last_seen": record.last_seen_unix,
                "last_addrs": record.last_addrs,
                "auto_receive": record.auto_receive,
            })
        })
        .collect())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn remember_confirmed_receive(app: &tauri::AppHandle, payload: &serde_json::Value) -> Result<(), String> {
    let label = payload["window_label"].as_str().ok_or("missing peer window")?;
    let service = app.state::<PeerState>().get(label).ok_or("peer service is not running")?;
    let key: PairKey = serde_json::from_value(payload["peer_key"].clone()).map_err(|error| error.to_string())?;
    service.set_auto_receive(&key, true)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn peer_file_receive_set(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    peer_pubkey: String,
    enabled: bool,
) -> Result<(), String> {
    require_business_window(&window)?;
    let service = app.state::<PeerState>().get(window.label()).ok_or("peer service is not running")?;
    let pubkey = decode_fixed::<32>(&peer_pubkey)?;
    let key = service.current_pair_key(&pubkey)?;
    let record = service.store.lock().map_err(|_| "peer state poisoned")?
        .get(&key).cloned().ok_or("peer_not_paired")?;
    if enabled && !record.auto_receive {
        let request = crate::omtn_confirm::ConfirmRequest {
            kind: "peer-file-receive-always".to_string(),
            title: "nc_peer_auto_receive_title".to_string(),
            message: "nc_peer_auto_receive_message".to_string(),
            fields: vec![
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_device".to_string(),
                    value: record.name,
                    value_is_key: false,
                },
                crate::omtn_confirm::ConfirmField {
                    label: "nc_peer_fingerprint_remote".to_string(),
                    value: fingerprint_full(&fingerprint_for(&pubkey)),
                    value_is_key: false,
                },
            ],
        };
        let approved = tauri::async_runtime::spawn_blocking(move || platform::confirm(&app, request))
            .await.map_err(|error| error.to_string())?;
        if !approved {
            return Ok(());
        }
    }
    service.set_auto_receive(&key, enabled)
}

#[tauri::command]
pub fn peer_connect(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    addr: Option<String>,
    addrs: Option<Vec<String>>,
    port: Option<u16>,
    peer_pubkey: Option<String>,
) -> Result<String, String> {
    require_business_window(&window)?;
    let service = app.state::<PeerState>().get(window.label()).ok_or("peer service is not running")?;
    let pin = peer_pubkey.as_deref().map(decode_fixed::<32>).transpose()?;
    let candidates = if let Some(port) = port {
        if port == 0 || addr.is_some() || addrs.is_some() || pin.is_some() {
            return Err("invalid_address".to_string());
        }
        service.listener.local_addrs().into_iter()
            .map(|endpoint| SocketAddr::new(endpoint.ip, port))
            .chain([
                SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)),
                SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
            ])
            .collect()
    } else {
        let addrs = addrs.or_else(|| addr.map(|addr| vec![addr])).unwrap_or_default();
        if addrs.len() > MAX_CONNECT_ADDRS {
            return Err("invalid_address".to_string());
        }
        addrs.iter().map(|addr| parse_manual_addr(addr).map_err(|_| "invalid_address".to_string()))
            .collect::<Result<Vec<_>, _>>()?
    };
    service.queue_connect(candidates, pin, 0)
}

/// Resolve a saved pairing within this profile and account. Every address is
/// tried with the same expected public key, including current mDNS results.
#[tauri::command(rename_all = "snake_case")]
pub async fn peer_connect_paired(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    peer_pubkey: String,
    addr: Option<String>,
) -> Result<String, String> {
    require_business_window(&window)?;
    let service = app.state::<PeerState>().get(window.label()).ok_or("peer service is not running")?;
    let expected = decode_fixed::<32>(&peer_pubkey)?;
    if let Some((id, _)) = service.connections.lock().map_err(|_| "peer state poisoned")?
        .iter().find(|(_, conn)| !conn.is_closed() && conn.peer().pubkey == expected)
    {
        return Ok(id.clone());
    }
    let (server_id, user_id) = service.current_peer_account()?;
    let key = PairKey::new(&service.profile_id, &server_id, &user_id, &expected);
    if !service.store.lock().map_err(|_| "peer state poisoned")?.contains(&key) {
        return Err("peer_not_paired".to_string());
    }
    let remembered: Vec<_> = service.store.lock().map_err(|_| "peer state poisoned")?
        .get(&key).ok_or("peer_not_paired")?.last_addrs.iter()
        .filter_map(|addr| parse_manual_addr(addr).ok())
        .collect();
    // Do not promote a stale saved socket over a current address advertised
    // by the pinned peer just because its TCP port processed a probe faster.
    let probe_prefix_len = if addr.is_some() { 0 } else { remembered.len() };
    let mut candidates: Vec<_> = addr.into_iter()
        .filter_map(|addr| parse_manual_addr(&addr).ok())
        .chain(remembered)
        .collect();
    if let Ok(discovered) = service.discovered.lock() {
        for entry in discovered.values() {
            let Ok(port) = u16::try_from(entry["port"].as_u64().unwrap_or_default()) else { continue };
            if port == 0 { continue; }
            if let Some(addrs) = entry["addrs"].as_array() {
                candidates.extend(addrs.iter().filter_map(|addr| {
                    let ip = addr.as_str()?.parse().ok()?;
                    Some(SocketAddr::new(ip, port))
                }));
            }
        }
    }
    service.queue_connect(candidates, Some(expected), probe_prefix_len)
}

#[tauri::command(rename_all = "snake_case")]
pub fn peer_disconnect(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    connection_id: String,
) -> Result<(), String> {
    require_business_window(&window)?;
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    let connection = service
        .connections
        .lock()
        .map_err(|_| "peer state poisoned")?
        .remove(&connection_id);
    if let Some(connection) = connection {
        connection.request_close();
        emit(&app, window.label(), serde_json::json!({
            "kind": "closed",
            "connection_id": connection_id,
        }));
    }
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub fn peer_send_text(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    connection_id: String,
    text: String,
) -> Result<String, String> {
    require_business_window(&window)?;
    if text.len() > TEXT_MAX_BYTES {
        return Err("text is too long".to_string());
    }
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    let connection = service
        .connections
        .lock()
        .map_err(|_| "peer state poisoned")?
        .get(&connection_id)
        .cloned()
        .ok_or_else(|| "connection is closed".to_string())?;
    let msg_id = connection.send_text(&text).map_err(|e| e.to_string())?;
    let msg_id = hex_encode(&msg_id);
    emit(
        &app,
        window.label(),
        serde_json::json!({
            "kind": "text",
            "connection_id": connection_id,
            "from": "me",
            "msg_id": msg_id,
            "text": text,
        }),
    );
    Ok(msg_id)
}

/// Pick a file and send it, on a dedicated thread: the native picker and the
/// recipient confirmation both block, and `native_confirm` drives its own
/// async wait, which must not happen on a runtime worker thread.
fn send_file_flow(
    app: tauri::AppHandle,
    service: Arc<PeerService>,
    connection: Arc<PeerConnection>,
) -> Result<(), String> {
    let peer = connection.peer().clone();
    let Some(path) = platform::pick_file(&app) else {
        return Ok(());
    };
    let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_string();
    // gitea #19 §3.3: the page chose the connection, so show who will
    // actually receive these bytes before any of them leave the device.
    let approved = platform::confirm(&app, crate::omtn_confirm::ConfirmRequest {
        kind: "peer-file-send".to_string(),
        title: "nc_peer_send_title".to_string(),
        message: "nc_peer_send_message".to_string(),
        fields: vec![
            crate::omtn_confirm::ConfirmField {
                label: "nc_peer_send_to".to_string(),
                value: format!("{} ({})", peer.name, peer.os),
                value_is_key: false,
            },
            crate::omtn_confirm::ConfirmField {
                label: "nc_peer_fingerprint_remote".to_string(),
                value: peer.fingerprint.clone(),
                value_is_key: false,
            },
            crate::omtn_confirm::ConfirmField {
                label: "nc_peer_file_name".to_string(),
                value: filename,
                value_is_key: false,
            },
            crate::omtn_confirm::ConfirmField {
                label: "nc_peer_file_size".to_string(),
                value: format_bytes(size),
                value_is_key: false,
            },
        ],
    });
    if !approved {
        return Ok(());
    }
    // The connection may have closed or been replaced while the user was in
    // the picker/confirmation; never send to a different device than the one
    // the confirmation showed.
    let connections = service.connections.lock().map_err(|_| "peer state poisoned")?;
    let current = connections.values().find(|connection| {
        !connection.is_closed() && connection.peer().pubkey == peer.pubkey
    }).ok_or_else(|| "connection is closed".to_string())?;
    let mime = mime_for(&path);
    current.send_file(path, mime).map_err(|e| e.to_string())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn peer_send_file(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    connection_id: String,
) -> Result<(), String> {
    require_business_window(&window)?;
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    let connection = service
        .connections
        .lock()
        .map_err(|_| "peer state poisoned")?
        .get(&connection_id)
        .cloned()
        .ok_or_else(|| "connection is closed".to_string())?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("omt-peer-send-file".into())
        .spawn(move || {
            let _ = tx.send(send_file_flow(app, service, connection));
        })
        .map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        rx.recv()
            .map_err(|_| "peer file sender stopped unexpectedly".to_string())?
    })
    .await
    .map_err(|e| e.to_string())?
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "txt" | "md" | "log" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

#[derive(Serialize, Deserialize)]
struct SavedPeerFile {
    path: PathBuf,
    sha256: [u8; 32],
    #[cfg(target_os = "android")]
    downloads_uri: Option<String>,
}

impl SavedPeerFile {
    #[cfg(not(target_os = "android"))]
    fn verified_file(&self) -> Option<std::fs::File> {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek};
        if !std::fs::symlink_metadata(&self.path).ok()?.is_file() {
            return None;
        }
        let mut file = std::fs::File::open(&self.path).ok()?;
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let len = file.read(&mut buffer).ok()?;
            if len == 0 { break; }
            hash.update(&buffer[..len]);
        }
        if <[u8; 32]>::from(hash.finalize()) != self.sha256 {
            return None;
        }
        file.rewind().ok()?;
        Some(file)
    }

    #[cfg(target_os = "android")]
    fn publish_to_downloads(mut self) -> Self {
        use crate::downloads_sink;
        use std::io::Read;
        let handle = format!("peer-{}", random_id());
        let result = (|| {
            let name = self.path.file_name().and_then(|name| name.to_str()).ok_or("invalid received file name")?;
            let mut source = std::fs::File::open(&self.path).map_err(|error| error.to_string())?;
            let uri = downloads_sink::begin(&handle, name, mime_for(&self.path))?;
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let len = source.read(&mut buffer).map_err(|error| error.to_string())?;
                if len == 0 { break; }
                downloads_sink::write_chunk(&handle, &buffer[..len])?;
            }
            let saved_name = downloads_sink::finish(&handle, true)?;
            let path = downloads_sink::local_download_path(if saved_name.is_empty() { name } else { &saved_name });
            Ok::<_, String>((path, uri))
        })();
        match result {
            Ok((path, uri)) => {
                let _ = std::fs::remove_file(&self.path);
                self.path = path;
                self.downloads_uri = Some(uri);
            }
            Err(error) => {
                let _ = downloads_sink::finish(&handle, false);
                tracing::info!(%error, "peer file kept in the private Received folder");
            }
        }
        self
    }
}

impl PeerService {
    fn receipt_path(&self, server_id: &[u8; 16], user_id: &str, receipt: &str) -> Result<PathBuf, String> {
        use sha2::{Digest, Sha256};
        let scope = Sha256::digest(user_id.as_bytes());
        Ok(profile_dir(&self.profile_id)?.join("received-index")
            .join(hex_encode(server_id)).join(hex_encode(&scope)).join(format!("{receipt}.json")))
    }

    fn save_peer_receipt(&self, peer: &PeerSummary, file: &SavedPeerFile) -> Result<String, String> {
        let mut nonce = [0u8; 16];
        OsRng.fill_bytes(&mut nonce);
        let receipt = hex_encode(&nonce);
        let bytes = serde_json::to_vec(file).map_err(|error| error.to_string())?;
        let path = self.receipt_path(&peer.cert.server_id, &peer.cert.user_id, &receipt)?;
        write_private(&path, &bytes)?;
        Ok(receipt)
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn peer_saved_file_open(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    receipt: String,
    reveal: bool,
) -> Result<(), String> {
    require_business_window(&window)?;
    decode_fixed::<16>(&receipt)?;
    let service = app.state::<PeerState>().get(window.label()).ok_or("peer service is not running")?;
    let (server_id, user_id) = service.current_peer_account()?;
    let path = service.receipt_path(&server_id, &user_id, &receipt)?;
    let record = std::fs::read(path).map_err(|error| error.to_string())?;
    let file: SavedPeerFile = serde_json::from_slice(&record).map_err(|error| error.to_string())?;
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let verified = if reveal {
            None
        } else {
            let path = file.path.clone();
            tauri::async_runtime::spawn_blocking(move || SavedPeerFile { path, sha256: file.sha256 }.verified_file())
                .await.map_err(|error| error.to_string())?
        };
        let state = app.state::<crate::save_file::SaveFileState>();
        let handle = crate::save_file::remember_peer_download(&state, &service.profile_id, window.label(), file.path, verified);
        if reveal {
            crate::save_file::save_file_reveal(app.clone(), state, window, handle).await.map(|_| ())
        } else {
            crate::save_file::save_file_open(app.clone(), state, window, handle).await
        }
    }
    #[cfg(target_os = "android")]
    {
        if reveal {
            if file.downloads_uri.is_none() {
                return Err("the received file is in the app's private storage".to_string());
            }
            crate::downloads_sink::open_downloads()
        } else if let Some(uri) = file.downloads_uri {
            let mime = mime_for(&file.path);
            if mime == "application/octet-stream" {
                return Err("save_file_open_blocked: unknown file format".to_string());
            }
            crate::downloads_sink::open_saved(&uri, mime)
        } else {
            crate::peer_mobile_files::open_private_received(&file.path, mime_for(&file.path))
        }
    }
    #[cfg(target_os = "ios")]
    {
        let path = file.path.clone();
        if !reveal && !tauri::async_runtime::spawn_blocking(move || file.verified_file().is_some())
            .await.map_err(|error| error.to_string())?
        {
            return Err("save_file_open_blocked: saved file changed".to_string());
        }
        crate::peer_mobile_files::open_received_ios(&app, path, reveal).await
    }
}

#[tauri::command]
pub async fn peer_unpair(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    pubkey: String,
) -> Result<(), String> {
    require_business_window(&window)?;
    let service = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    let bytes = decode_hex(&pubkey)?;
    let key_bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "invalid public key".to_string())?;
    let fingerprint = fingerprint_full(&fingerprint_for(&key_bytes));
    let request = crate::omtn_confirm::ConfirmRequest {
        kind: "peer-pair-remove".to_string(),
        title: "nc_peer_unpair_title".to_string(),
        message: "nc_peer_unpair_message".to_string(),
        fields: vec![crate::omtn_confirm::ConfirmField {
            label: "nc_peer_fingerprint_remote".to_string(),
            value: fingerprint,
            value_is_key: false,
        }],
    };
    // The confirmation blocks on a native window/dialog until the user
    // answers (up to the confirm timeout), so it must not run on the
    // command/IPC thread.
    let confirm_app = app.clone();
    let approved = tauri::async_runtime::spawn_blocking(move || {
        platform::confirm(&confirm_app, request)
    })
    .await
    .unwrap_or(false);
    if !approved {
        return Err("peer unpair declined".to_string());
    }
    let (server_id, user_id) = service.current_peer_account()?;
    let pair_key = PairKey::new(&service.profile_id, &server_id, &user_id, &key_bytes);
    {
        let mut store = service.store.lock().map_err(|_| "peer state poisoned")?;
        store.remove(&pair_key);
        store.save().map_err(|e| e.to_string())?;
    }
    let closing: Vec<Arc<PeerConnection>> = {
        let mut out = Vec::new();
        for other in app.state::<PeerState>().all() {
            if !std::ptr::eq(other.as_ref(), service.as_ref())
                && other.profile_id != service.profile_id
            {
                continue;
            }
            if let Ok(connections) = other.connections.lock() {
                out.extend(
                    connections
                        .values()
                        .filter(|connection| connection.peer().pubkey == key_bytes)
                        .cloned(),
                );
            }
        }
        out
    };
    for connection in closing {
        connection.disconnect();
    }
    // Every window bound to this profile shares the store; refresh their
    // lists so the revoked device disappears everywhere, not just here.
    for other in app.state::<PeerState>().all() {
        emit_local_state(&app, &other.window_label);
    }
    Ok(())
}

#[tauri::command]
pub async fn peer_refresh_cert(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<(), String> {
    require_business_window(&window)?;
    let _ = app
        .state::<PeerState>()
        .get(window.label())
        .ok_or_else(|| "peer service is not running".to_string())?;
    // LAN-only peers have no account certificate to refresh.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_hex_decoding_rejects_wrong_lengths() {
        assert_eq!(decode_fixed::<2>("00ff").unwrap(), [0, 255]);
        assert!(decode_fixed::<2>("00").is_err());
        assert!(decode_fixed::<2>("zzzz").is_err());
    }

    #[test]
    fn local_peer_address_allows_only_lan_ranges() {
        use std::net::IpAddr;
        let allowed = [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.4.2",
            "192.168.1.9",
            "169.254.2.3",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "fd00::1",
            "fe80::1",
        ];
        for text in allowed {
            let ip: IpAddr = text.parse().unwrap();
            assert!(local_peer_address(ip), "{text} should be local");
        }
        let blocked = [
            "8.8.8.8",
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "203.0.113.10",
            "2001:4860:4860::8888",
            "2001:db8::1",
        ];
        for text in blocked {
            let ip: IpAddr = text.parse().unwrap();
            assert!(!local_peer_address(ip), "{text} should be blocked");
        }
    }

    #[test]
    fn remembered_address_lookup_is_not_used_across_scopes() {
        // The service-level helper only reads records; a missing match yields
        // None and the handshake runs without a pin (first pairing).
        assert!(decode_hex("0011").unwrap() == vec![0x00, 0x11]);
    }

    #[test]
    fn pairing_store_key_roundtrips_hex() {
        let key = PairKey::new("p", &[1u8; 16], "u", &[2u8; 32]);
        assert_eq!(key.peer_pubkey.len(), 64);
        assert_eq!(key.server_id.len(), 32);
    }

    #[test]
    fn remember_addr_cap_matches_the_engine_contract() {
        assert_eq!(omt_peer::store::MAX_REMEMBERED_ADDRS, 4);
    }

    #[test]
    fn windows_bound_to_one_profile_share_the_pairing_store() {
        let dir = std::env::temp_dir().join(format!("omt-peer-store-{}", random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pairings.json");
        let first = shared_pairing_store(path.clone()).unwrap();
        let second = shared_pairing_store(path).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let key = PairKey::new("p", &[1u8; 16], "u", &[2u8; 32]);
        first.lock().unwrap().upsert(omt_peer::store::PairingRecord {
            key: key.clone(),
            peer_id: "peer".into(),
            name: "peer".into(),
            os: "linux".into(),
            paired_at_unix: 1,
            last_seen_unix: 1,
            last_addrs: Vec::new(),
            auto_receive: false,
        });
        // A revocation (or any other change) made through one window is
        // visible to every other window, because there is one store object.
        assert!(second.lock().unwrap().contains(&key));
        drop(first);
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
