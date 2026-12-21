pub use omt_common::message::TerminalMessage;
use omt_common::proto::{decode_frame, terminal_msg_to_frame};

mod browser_message;
mod browsers;
mod client_message;
mod connection;
mod frame_policy;
mod hub;
mod observer;
mod p2p;
mod pumps;
#[cfg(test)]
mod test_support;

pub use self::connection::{handle_browser_ws, handle_client_ws};

use self::pumps::{browser_read_pump, client_read_pump, client_write_pump, write_pump};

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::metrics;
#[derive(Clone)]
pub(crate) struct RelayContext {
    pub node_id: u16,
    pub store: Arc<omts_storage::Store>,
    pub hub: Arc<RelayHub>,
}

pub(crate) async fn other_online_node(store: &omts_storage::Store, node_id: u16, device_id: &str) -> Option<u16> {
    store
        .live_device_route(device_id)
        .await
        .ok()
        .flatten()
        .filter(|route| route.online && route.node_id != node_id)
        .map(|route| route.node_id)
}

pub(crate) use axum::extract::ws::{Message, WebSocket};
pub(crate) use futures_util::{SinkExt, StreamExt};
pub(crate) use omt_common::proto::MsgType;

/// Encode a server-generated TerminalMessage into a binary frame.
/// Returns empty Vec on encoding failure (logged as warning).
fn encode_server_msg(msg: &TerminalMessage) -> Vec<u8> {
    match terminal_msg_to_frame(msg) {
        Ok(data) => data,
        Err(e) => {
            tracing::warn!("failed to encode server message: {}", e);
            Vec::new()
        }
    }
}

// =========================================================================
// Public types
// =========================================================================

pub struct ClientInfo {
    pub device_id: String,
    pub client_key: String,
    pub remote_addr: String,
    pub client_version: String,
    pub client_os: String,
    pub protocol_version: String,
}

// =========================================================================
// Internal hub structures
// =========================================================================

/// Frame type carried on the per-client write channel. `Binary` is the
/// steady-state payload; `Close` is a side-band signal used by the takeover
/// path to deliver an explicit WebSocket close frame (with a specific code
/// like `CLOSE_TAKEOVER_EVICTED`) before dropping the transport, so the
/// evicted client can distinguish "you were kicked" from "network error"
/// and exit instead of reconnecting into a takeover ping-pong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutFrame {
    Binary(Vec<u8>),
    Close { code: u16, reason: String },
}

struct ClientEntry {
    tx: mpsc::Sender<OutFrame>,
    remote_addr: String,
    client_version: String,
    client_os: String,
    protocol_version: String,
    /// `device_connections.conn_epoch` claimed by THIS transport at connect.
    /// The heartbeat tick compares it against the DB — a mismatch means a
    /// newer connection took over (possibly on another node) and this
    /// transport is a zombie to evict. 0 = not claimed (pre-claim window or
    /// legacy unit-test registration).
    conn_epoch: i64,
}

/// Auth snapshot a browser WS was admitted under, re-checked by the
/// heartbeat tick (P0-2: revocation on ANY node must close browsers on
/// EVERY node within one tick).
#[derive(Clone, Debug, Eq, PartialEq)]
struct BrowserAuthExpectation {
    role: String,
    auth_version: u64,
}

// Each queued payload owns byte permits. Receivers release them when the
// pump takes a frame; at most one additional frame is in the socket send.
const BROWSER_QUEUE_BYTES: usize = 16 * 1024 * 1024;
struct QueuedBrowserFrame {
    bytes: axum::body::Bytes,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
struct BrowserSender {
    tx: mpsc::Sender<QueuedBrowserFrame>,
    budget: Arc<tokio::sync::Semaphore>,
    overflow: tokio::sync::watch::Sender<bool>,
}
impl BrowserSender {
    fn try_send(
        &self,
        bytes: axum::body::Bytes,
    ) -> Result<(), mpsc::error::TrySendError<axum::body::Bytes>> {
        use mpsc::error::TrySendError;
        let permit = match u32::try_from(bytes.len())
            .ok()
            .and_then(|n| self.budget.clone().try_acquire_many_owned(n).ok())
        {
            Some(permit) => permit,
            None => {
                self.overflow.send_replace(true);
                return Err(TrySendError::Full(bytes));
            }
        };
        self.tx
            .try_send(QueuedBrowserFrame {
                bytes,
                _permit: permit,
            })
            .map_err(|e| match e {
                TrySendError::Full(frame) => {
                    self.overflow.send_replace(true);
                    TrySendError::Full(frame.bytes)
                }
                TrySendError::Closed(frame) => TrySendError::Closed(frame.bytes),
            })
    }
}
pub struct BrowserReceiver(
    mpsc::Receiver<QueuedBrowserFrame>,
    tokio::sync::watch::Receiver<bool>,
);
impl BrowserReceiver {
    pub async fn recv(&mut self) -> Option<axum::body::Bytes> {
        if *self.1.borrow() {
            self.discard();
            return None;
        }
        tokio::select! {
            biased;
            _ = self.1.changed() => { self.discard(); None }
            frame = self.0.recv() => frame.map(|frame| frame.bytes),
        }
    }
    fn discard(&mut self) {
        self.0.close();
        while self.0.try_recv().is_ok() {}
    }
    #[cfg(test)]
    pub fn try_recv(&mut self) -> Result<axum::body::Bytes, mpsc::error::TryRecvError> {
        if *self.1.borrow() {
            self.discard();
            return Err(mpsc::error::TryRecvError::Disconnected);
        }
        self.0.try_recv().map(|frame| frame.bytes)
    }
}

struct BrowserEntry {
    tx: BrowserSender,
    last_relay_probe: Option<Instant>,
    /// Owning user_id. Used by logout to kick all browser WS belonging to
    /// a freshly-logged-out user (B3). Empty string = anonymous (legacy
    /// test-only call sites of `register_browser`).
    user_id: String,
    channel_id: Option<String>,
    keep_active_p2p: bool,
    /// `None` for legacy/anonymous registrations (not auth-rechecked);
    /// `Some` for production browser connections registered with their
    /// post-upgrade auth snapshot.
    expected_auth: Option<BrowserAuthExpectation>,
    /// #208: this viewer's sender_id, learned from its own frame headers.
    /// Maps the conn onto omtc-reported per-viewer P2P path state for the
    /// broadcast filter.
    sender_id: u32,
}

struct SessionRoute {
    device_id: String,
    client_key: String,
    /// Last-page frozen view (feature train 2026-10): set when the route
    /// was (re)installed for a DEAD row (exited/lost/error) so the
    /// browser→client choke point can refuse everything except the
    /// refresh that serves the cached page. Live-session routes are never
    /// frozen.
    frozen: bool,
}

#[derive(Clone, Copy)]
struct SessionActivityMemo {
    active: bool,
    published: Option<bool>,
    last_output_at: Instant,
}

/// A terminal is considered busy until it has produced no real PTY output
/// for this long. Snapshot replay is explicitly excluded at the omtc edge.
///
/// This threshold only drives the node-tick sweep for omtc builds OLDER than
/// [`ACTIVITY_REPORTING_CLIENT_VERSION`]; those cannot report idle
/// transitions themselves. Newer omtc owns its idle timing (configurable via
/// client.conf), replays state on every reconnect, and its markers drive the
/// transitions — sweeping those sessions here would clamp any longer
/// user-configured idle window back to this constant.
pub const SESSION_ACTIVITY_IDLE_AFTER: Duration = Duration::from_secs(15);

/// First omtc release that reports output-activity transitions itself
/// (CLIENT 3.48.0 activity reporting). Session routes whose omtc reports a
/// version at or above this are exempt from the legacy idle sweep.
pub const ACTIVITY_REPORTING_CLIENT_VERSION: (u32, u32, u32) = (3, 48, 0);

const OBSERVER_RECOVERY_WINDOW: Duration = Duration::from_secs(20);
const OBSERVER_BUFFER_MAX_FRAMES: usize = 256;
const OBSERVER_BUFFER_MAX_BYTES: usize = 256 * 1024;
/// Issue #182: cap on live observer channels per session — hello spam used
/// to grow the map without bound (fresh channels never expire on their own).
pub(crate) const MAX_OBSERVER_CHANNELS_PER_SESSION: usize = 16;

#[derive(Clone)]
struct BufferedObserverFrame {
    seq: u64,
    frame: Vec<u8>,
}

struct SessionObserverStream {
    frames: VecDeque<BufferedObserverFrame>,
    total_bytes: usize,
    truncated: bool,
}

impl SessionObserverStream {
    fn new() -> Self {
        Self {
            frames: VecDeque::new(),
            total_bytes: 0,
            truncated: false,
        }
    }

    fn low_seq(&self) -> Option<u64> {
        self.frames.front().map(|frame| frame.seq)
    }

    fn high_seq(&self) -> Option<u64> {
        self.frames.back().map(|frame| frame.seq)
    }

    fn push(&mut self, seq: u64, frame: Vec<u8>) -> usize {
        if self.high_seq().is_some_and(|last| seq <= last) {
            return 0;
        }
        let mut evictions = 0;
        self.total_bytes += frame.len();
        self.frames.push_back(BufferedObserverFrame { seq, frame });
        while self.frames.len() > OBSERVER_BUFFER_MAX_FRAMES
            || self.total_bytes > OBSERVER_BUFFER_MAX_BYTES
        {
            if let Some(evicted) = self.frames.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.frame.len());
                self.truncated = true;
                evictions += 1;
            } else {
                break;
            }
        }
        evictions
    }
}

struct ObserverChannel {
    user_id: String,
    resume_token: Vec<u8>,
    connection_epoch: u64,
    last_acked_seq: u64,
    conn_id: Option<String>,
    expires_at: Option<Instant>,
}

pub struct PendingAuthorizePubkey {
    device_id: String,
    client_key: String,
    tx: tokio::sync::oneshot::Sender<omt_common::proto::v3::AuthorizePubkeyAckBody>,
}

struct HubInner {
    /// device_id → client_key → entry
    clients: HashMap<String, HashMap<String, ClientEntry>>,
    /// session_id → conn_id → entry
    browsers: HashMap<String, HashMap<String, BrowserEntry>>,
    /// session_id → route
    session_routes: HashMap<String, SessionRoute>,
    /// Process-local debounce state. The durable state lives on the session
    /// row; this memo keeps the output hot path free of per-frame DB writes.
    session_activity: HashMap<String, SessionActivityMemo>,
    /// session_id → last files tab CWD (for syncing across observers)
    files_cwd: HashMap<String, String>,
    /// session_id → channel_id → observer channel
    observer_channels: HashMap<String, HashMap<String, ObserverChannel>>,
    /// session_id → shared browser replay stream
    observer_streams: HashMap<String, SessionObserverStream>,
    /// session_id → last time a reconcile reported it live. Recent entries
    /// veto lost-marking (see `confirm_lost_candidate`).
    reconcile_live_at: HashMap<String, std::time::Instant>,
    /// session_id → first reconcile that did NOT report it (lost candidate).
    lost_candidates: HashMap<String, std::time::Instant>,
    /// device_id → client_key (the omtc pid) of the most recent registration.
    /// Deliberately NOT cleared on disconnect: a same-pid reconnect after a
    /// WS blip must still compare equal. Process-local memory — lost on omts
    /// restart, which conservatively degrades `same_process` to false.
    last_device_pid: HashMap<String, String>,
    /// #208: session_id → P2P data plane state (per-viewer path state, grant
    /// memo, SIGNAL attempt routing). See `p2p.rs`.
    p2p: HashMap<String, p2p::P2pSessionState>,
}

/// How long a live report keeps vetoing lost-marking. Reconciles from the
/// authoritative and a shadow transport land within seconds of each other;
/// anything older than this window cannot be trusted to represent the
/// device's current holder state anyway.
const RECONCILE_LIVE_MEMO_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// Upper bound on the orphan-kill frames one reconcile sends back to a
/// device. The device sends a new snapshot on connect and then every 60 s
/// as best effort, so a real backlog converges over a few frames; a frame
/// of made-up ids (issue #16 W2-02) costs at most this much.
pub(super) const RECONCILE_ORPHAN_KILLS_PER_FRAME: u32 = 256;

impl HubInner {
    fn new() -> Self {
        HubInner {
            clients: HashMap::new(),
            browsers: HashMap::new(),
            session_routes: HashMap::new(),
            session_activity: HashMap::new(),
            files_cwd: HashMap::new(),
            observer_channels: HashMap::new(),
            observer_streams: HashMap::new(),
            reconcile_live_at: HashMap::new(),
            lost_candidates: HashMap::new(),
            last_device_pid: HashMap::new(),
            p2p: HashMap::new(),
        }
    }

    fn prune_expired_observer_channels(&mut self, session_id: &str) {
        let now = Instant::now();
        if let Some(channel_map) = self.observer_channels.get_mut(session_id) {
            channel_map.retain(|_channel_id, channel| {
                channel
                    .expires_at
                    .map(|deadline| deadline > now)
                    .unwrap_or(true)
            });
            if channel_map.is_empty() {
                self.observer_channels.remove(session_id);
                self.observer_streams.remove(session_id);
            }
        }
    }
}

// =========================================================================
// RelayHub
// =========================================================================

type HubCallback = RwLock<Option<Arc<dyn Fn(&str) + Send + Sync>>>;

pub struct PendingDeviceRename {
    pub device_id: String,
    pub client_key: String,
    pub tx: tokio::sync::oneshot::Sender<omt_common::proto::v3::DeviceRenameAckBody>,
}

pub struct PendingSessionRename {
    pub device_id: String,
    pub client_key: String,
    pub tx: tokio::sync::oneshot::Sender<omt_common::proto::v3::SessionRenameAckBody>,
}

pub struct RelayHub {
    pub(crate) device_relay: crate::device_relay::DeviceRelay,
    inner: RwLock<HubInner>,
    relay_node_id: u16,
    on_client_connect: HubCallback,
    on_client_disconnect: HubCallback,
    /// #208: this node's advertised STUN endpoint (host:port), set once at
    /// startup from env. Empty = no P2P grants can carry an address (the
    /// grant evaluator then denies).
    pub stun_public_addr: std::sync::OnceLock<String>,
    /// Waiters for `TypeDeviceRenameRequest` → `TypeDeviceRenameAck` round-trips
    /// (Sprint 2 B4). The HTTP handler inserts a oneshot sender keyed by
    /// `request_id` before sending the frame, then awaits with a timeout.
    /// The client-frame dispatch arm below resolves the waiter.
    pub pending_rename: std::sync::Mutex<std::collections::HashMap<u64, PendingDeviceRename>>,
    pub next_rename_request_id: std::sync::atomic::AtomicU64,
    /// Mirrors `pending_rename` for `TypeSessionRenameRequest → Ack` round-trips.
    /// Separate map + id space so session/device rename round-trips never
    /// collide on request_id values.
    pub pending_session_rename:
        std::sync::Mutex<std::collections::HashMap<u64, PendingSessionRename>>,
    pub next_session_rename_request_id: std::sync::atomic::AtomicU64,
    pub pending_authorize_pubkey:
        std::sync::Mutex<std::collections::HashMap<u64, PendingAuthorizePubkey>>,
    pub next_authorize_pubkey_request_id: std::sync::atomic::AtomicU64,
    /// Per-user file-transfer relay policy: deny switch + token bucket over
    /// the relayed data frames (see `crate::file_relay`).
    pub file_gate: crate::file_relay::FileRelayGate,
    /// Set by `new_arc` so throttled forwards can re-enter the hub from a
    /// spawned task. Handlers degrade to immediate forwarding when unset
    /// (plain `new()` hubs in unit tests).
    self_weak: std::sync::OnceLock<std::sync::Weak<RelayHub>>,
    /// Tests only: which of a reconcile frame's session-list reads must
    /// fail from now on — the one before storage, the one after (see
    /// `fail_reconcile_reads`) — to pin that a failed read makes the
    /// reconcile infer nothing.
    #[cfg(test)]
    pub(super) reconcile_fail_reads: std::sync::Mutex<[bool; 2]>,
}

/// Custom close code sent to old client during takeover
const CLOSE_ALREADY_CONNECTED: u16 = 4000;
/// Multi-node §3.2: this node does not own the session's device — the
/// `moved` frame carries the owning node_id; the browser reconnects via the
/// /n<node_id>/ sub-path.
pub(crate) const CLOSE_MOVED: u16 = 4001;

/// Close code sent when a client is evicted by the takeover timeout path.
/// A client that receives this code must exit cleanly without reconnecting —
/// otherwise multiple `omtc takeover` processes sharing the same
/// device identity would ping-pong evictions forever. See docs/reference/client.md.
pub(crate) const CLOSE_TAKEOVER_EVICTED: u16 = 4002;
const CLOSE_REPLACE_RELAY: u16 = 4003;
