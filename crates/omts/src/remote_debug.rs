use axum::extract::ws::{Message, WebSocket};
use base64::Engine;
use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

const PENDING_OPERATOR_HELLO_MAX_BYTES: usize = 4 * 1024;
const REMOTE_DEBUG_CHANNEL_CAPACITY: usize = 4;
const REMOTE_DEBUG_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const REMOTE_DEBUG_MAX_SESSIONS_PER_USER: usize = 4;
const REMOTE_DEBUG_MAX_SESSIONS_GLOBAL: usize = 32;

/// Absolute ceiling on a debug session's total TTL budget (measured from
/// creation). `extend_session` renews additively by request of the page
/// (each UI press is +600s), but the budget is clamped to this cap so a
/// kept-alive session cannot accumulate an unbounded lifetime — the
/// round-4 review note on the logout path called out that the additive
/// renewal "bounds nothing absolute"; this constant is that bound.
const REMOTE_DEBUG_MAX_TOTAL_TTL: Duration = Duration::from_secs(2 * 60 * 60);

/// Maximum failed `attach_operator` calls allowed from a single source IP
/// inside `FAILED_ATTACH_WINDOW` before further attempts are rejected. The
/// authorization code is 16 chars but the generator upper-cases the base62
/// stream, so the real alphabet is 36 symbols — ~83 bits of entropy (issue
/// #184 N6; the old "~95 bits" claim ignored the case collapse). Brute
/// force is still infeasible; this rate limit is defense in depth against
/// a noisy partial-leak attacker (e.g. shoulder-surf grabbing the first
/// half of a code).
///
/// Charging is per source IP — NOT per session — so a stranger blasting
/// random codes can never destroy or lock an unrelated operator's active
/// session. That was the regression the per-session-destroy v1 introduced.
const REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP: usize = 5;
const REMOTE_DEBUG_FAILED_ATTACH_WINDOW: Duration = Duration::from_secs(60);

/// Length of the human-shareable operator authorization code. The generator
/// upper-cases its base62 output (phones auto-capitalize), so the effective
/// alphabet is 36 symbols: 16 × log2(36) ≈ 83 bits. Still far past the
/// brute-force horizon; partial-leak scenarios are what the per-IP rate
/// limit is for.
pub(crate) const REMOTE_DEBUG_CODE_LEN: usize = 16;
// Compile-time floor: >=12 base62 chars (~71 bits) keeps brute force
// infeasible. Was a runtime assert in a test; const-evaluated here so it
// cannot regress silently.
const _: () = assert!(
    REMOTE_DEBUG_CODE_LEN >= 12,
    "REMOTE_DEBUG_CODE_LEN must stay >=12 chars (~71 bits min)"
);

#[derive(Debug, Clone, Serialize)]
pub struct RemoteDebugSessionCreated {
    pub code: String,
    pub page_token: String,
    pub ttl_seconds: u64,
    /// Multi-node (#197 §7): the receiving node's id — the UI appends the
    /// `@n<id>` tag to the DISPLAYED code only; the raw `code` stays the
    /// internal key for every API/WS route.
    pub node_id: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDebugAttachError {
    NotFound,
    Expired,
    InvalidPageToken,
    AlreadyAttached,
    /// The caller's source IP has too many recent `attach_operator` failures.
    /// Treated like a transient lockout: the WS upgrade is closed, the
    /// authorization code itself is left untouched so the legitimate operator
    /// can still attach from a different network location.
    RateLimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDebugCreateError {
    CapacityExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDebugForwardResult {
    Delivered,
    Unavailable,
    SlowPeer,
    Oversized,
}

struct RemoteDebugSession {
    owner_user_id: String,
    page_token: String,
    created_at: Instant,
    ttl: Duration,
    page_tx: Option<mpsc::Sender<Vec<u8>>>,
    operator_tx: Option<(u64, mpsc::Sender<Vec<u8>>)>,
    operator_generation: u64,
    page_attached_once: bool,
    pending_operator_hello: Option<PendingOperatorHello>,
    revoked_tx: watch::Sender<bool>,
}

struct PendingOperatorHello {
    operator_generation: u64,
    payload: Vec<u8>,
}

impl RemoteDebugSession {
    fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.created_at) > self.ttl
    }
}

pub struct RemoteDebugHub {
    sessions: DashMap<String, RemoteDebugSession>,
    ttl: Duration,
    /// Per-source-IP sliding window of `attach_operator` failure timestamps.
    /// Trimmed lazily on each touch; entries with empty deques are evicted to
    /// keep the map bounded under arbitrary IP churn.
    failed_attach_attempts: Mutex<HashMap<String, VecDeque<Instant>>>,
    create_guard: Mutex<()>,
}

impl RemoteDebugHub {
    pub fn new(ttl: Duration) -> Self {
        Self {
            sessions: DashMap::new(),
            ttl,
            failed_attach_attempts: Mutex::new(HashMap::new()),
            create_guard: Mutex::new(()),
        }
    }

    pub fn create_session_for_user(
        &self,
        owner_user_id: &str,
    ) -> Result<RemoteDebugSessionCreated, RemoteDebugCreateError> {
        let _guard = self.create_guard.lock().unwrap();
        self.prune_expired();
        if self.sessions.len() >= REMOTE_DEBUG_MAX_SESSIONS_GLOBAL
            || self
                .sessions
                .iter()
                .filter(|entry| entry.owner_user_id == owner_user_id)
                .count()
                >= REMOTE_DEBUG_MAX_SESSIONS_PER_USER
        {
            return Err(RemoteDebugCreateError::CapacityExceeded);
        }
        let code = self.generate_code();
        let page_token = Uuid::new_v4().to_string();
        let (revoked_tx, _revoked_rx) = watch::channel(false);
        self.sessions.insert(
            code.clone(),
            RemoteDebugSession {
                owner_user_id: owner_user_id.to_string(),
                page_token: page_token.clone(),
                created_at: Instant::now(),
                ttl: self.ttl,
                page_tx: None,
                operator_tx: None,
                operator_generation: 0,
                page_attached_once: false,
                pending_operator_hello: None,
                revoked_tx,
            },
        );
        Ok(RemoteDebugSessionCreated {
            code,
            page_token,
            ttl_seconds: self.ttl.as_secs(),
            node_id: 0, // filled in by the HTTP layer from this node's id
        })
    }

    pub fn remove_session(&self, code: &str) -> bool {
        let Some((_, session)) = self.sessions.remove(code) else {
            return false;
        };
        let _ = session.revoked_tx.send(true);
        true
    }

    pub fn remove_sessions_for_user(&self, owner_user_id: &str) -> usize {
        if owner_user_id.is_empty() {
            return 0;
        }
        let codes = self
            .sessions
            .iter()
            .filter(|entry| entry.owner_user_id == owner_user_id)
            .map(|entry| entry.key().clone())
            .collect::<Vec<_>>();
        codes
            .iter()
            .filter(|code| self.remove_session(code))
            .count()
    }

    #[cfg(test)]
    fn create_session(&self) -> RemoteDebugSessionCreated {
        self.create_session_for_user(&Uuid::new_v4().to_string())
            .unwrap()
    }

    fn generate_code(&self) -> String {
        loop {
            let bytes = *Uuid::new_v4().as_bytes();
            let code = base64::engine::general_purpose::STANDARD_NO_PAD
                .encode(bytes)
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(REMOTE_DEBUG_CODE_LEN)
                .collect::<String>()
                .to_uppercase();
            if code.len() == REMOTE_DEBUG_CODE_LEN && !self.sessions.contains_key(&code) {
                return code;
            }
        }
    }

    fn prune_expired(&self) {
        let now = Instant::now();
        let codes = self
            .sessions
            .iter()
            .filter(|entry| entry.expired(now))
            .map(|entry| entry.key().clone())
            .collect::<Vec<_>>();
        for code in codes {
            self.remove_session(&code);
        }
    }

    fn session_mut(
        &self,
        code: &str,
    ) -> Result<dashmap::mapref::one::RefMut<'_, String, RemoteDebugSession>, RemoteDebugAttachError>
    {
        let Some(session) = self.sessions.get_mut(code) else {
            return Err(RemoteDebugAttachError::NotFound);
        };
        if session.expired(Instant::now()) {
            drop(session);
            self.remove_session(code);
            return Err(RemoteDebugAttachError::Expired);
        }
        Ok(session)
    }

    fn subscribe_revocation(
        &self,
        code: &str,
    ) -> Result<watch::Receiver<bool>, RemoteDebugAttachError> {
        Ok(self.session_mut(code)?.revoked_tx.subscribe())
    }

    pub fn attach_page(
        &self,
        code: &str,
        page_token: &str,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> Result<(), RemoteDebugAttachError> {
        let mut session = self.session_mut(code)?;
        if session.page_token != page_token {
            return Err(RemoteDebugAttachError::InvalidPageToken);
        }
        if session.page_tx.is_some() {
            return Err(RemoteDebugAttachError::AlreadyAttached);
        }
        session.page_attached_once = true;
        session.page_tx = Some(tx.clone());
        if let Some(pending) = session.pending_operator_hello.take() {
            let len = pending.payload.len();
            if tx.try_send(pending.payload).is_err() {
                tracing::warn!(
                    relay = %remote_debug_relay_label(code),
                    bytes = len,
                    "remote debug pending operator hello could not be delivered to page"
                );
                session.page_tx = None;
            } else {
                tracing::debug!(
                    relay = %remote_debug_relay_label(code),
                    bytes = len,
                    "remote debug delivered pending operator hello to page"
                );
            }
        }
        Ok(())
    }

    pub fn attach_operator(
        &self,
        code: &str,
        tx: mpsc::Sender<Vec<u8>>,
        peer_ip: &str,
    ) -> Result<u64, RemoteDebugAttachError> {
        // Atomic check + pre-charge: a concurrent burst from one IP cannot
        // bypass the threshold by all reading "below limit" before any of
        // them increments. The pre-charge is refunded if the lookup turns
        // out to succeed. Codex review pointed this race out.
        if !self.try_charge_attach_attempt(peer_ip) {
            tracing::warn!(
                peer_ip = %peer_ip,
                limit = REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP,
                "remote debug operator attach rate-limited (per-IP failure threshold exceeded)"
            );
            return Err(RemoteDebugAttachError::RateLimited);
        }
        let mut session = match self.session_mut(code) {
            Ok(s) => s,
            Err(err) => {
                // Pre-charge stays in place — this attempt counts toward the
                // sliding window. Wrong-token / already-attached errors are
                // not produced by attach_operator today, but if a future
                // variant adds them they would also legitimately count as
                // failed attach attempts from the caller's IP.
                return Err(err);
            }
        };
        session.operator_generation += 1;
        let generation = session.operator_generation;
        session.operator_tx = Some((generation, tx));
        session.pending_operator_hello = None;
        drop(session);
        self.refund_attach_attempt(peer_ip);
        Ok(generation)
    }

    /// Atomic combined "check threshold + record an attempt" under a single
    /// mutex acquisition. Returns false if `peer_ip` is already at-or-above
    /// the per-IP failure threshold inside the sliding window; the caller
    /// MUST treat that as `RateLimited` and not look the code up.
    ///
    /// Returning true also pre-charges the attempt as a failure. The caller
    /// is expected to call `refund_attach_attempt` after a successful code
    /// lookup; otherwise the attempt counts toward the IP's window.
    ///
    /// Empty `peer_ip` (internal/test call sites) bypasses the limiter
    /// entirely.
    ///
    /// Hot path stays O(1) — only the calling IP's window is trimmed
    /// inline. Globally bounded growth from rotating-IP attackers is
    /// handled by the periodic `prune_attach_failures` sweep wired to the
    /// existing 120s cleanup tick in `main.rs`.
    fn try_charge_attach_attempt(&self, peer_ip: &str) -> bool {
        if peer_ip.is_empty() {
            return true;
        }
        let now = Instant::now();
        let mut map = self.failed_attach_attempts.lock().unwrap();
        let window = map.entry(peer_ip.to_string()).or_default();
        while window
            .front()
            .is_some_and(|t| now.duration_since(*t) > REMOTE_DEBUG_FAILED_ATTACH_WINDOW)
        {
            window.pop_front();
        }
        if window.len() >= REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP {
            return false;
        }
        window.push_back(now);
        true
    }

    /// Periodic global eviction of expired per-IP failure buckets. Called
    /// from the cleanup tick in `main.rs` so a drive-by attacker rotating
    /// IPs never accumulates state for the omts process lifetime, while
    /// keeping the hot path O(1).
    pub fn prune_attach_failures(&self) {
        let now = Instant::now();
        let mut map = self.failed_attach_attempts.lock().unwrap();
        prune_expired_attach_buckets(&mut map, now);
    }

    /// Undo the pre-charge made by `try_charge_attach_attempt` when the
    /// caller's lookup turned out to succeed. Removes the most recent entry
    /// for the IP — under contention this might pop a different concurrent
    /// caller's timestamp, but the count semantics still match the actual
    /// failure rate (a successful attempt always cancels exactly one
    /// pre-charged failure slot, no matter whose timestamp it removes).
    fn refund_attach_attempt(&self, peer_ip: &str) {
        if peer_ip.is_empty() {
            return;
        }
        let mut map = self.failed_attach_attempts.lock().unwrap();
        if let Some(window) = map.get_mut(peer_ip) {
            window.pop_back();
            if window.is_empty() {
                map.remove(peer_ip);
            }
        }
    }

    pub fn extend_session(
        &self,
        code: &str,
        page_token: &str,
        by: Duration,
    ) -> Result<Duration, RemoteDebugAttachError> {
        let mut session = self.session_mut(code)?;
        if session.page_token != page_token {
            return Err(RemoteDebugAttachError::InvalidPageToken);
        }
        session.ttl = session
            .ttl
            .saturating_add(by)
            .min(REMOTE_DEBUG_MAX_TOTAL_TTL);
        let elapsed = Instant::now().duration_since(session.created_at);
        Ok(session.ttl.saturating_sub(elapsed))
    }

    /// Release a session by (code, page_token) — the page's stop/failure
    /// path, so a session stops consuming the per-user quota immediately
    /// instead of waiting out its TTL. Missing and expired codes are
    /// already released (idempotent success); a wrong page token is
    /// rejected so one page cannot free another page's session.
    pub fn release_session(
        &self,
        code: &str,
        page_token: &str,
    ) -> Result<(), RemoteDebugAttachError> {
        {
            // Drop the dashmap Ref before remove_session: holding a read
            // guard across the same-key remove would deadlock.
            let Some(session) = self.sessions.get(code) else {
                return Ok(());
            };
            if session.expired(Instant::now()) {
                return Ok(());
            }
            if session.page_token != page_token {
                return Err(RemoteDebugAttachError::InvalidPageToken);
            }
        }
        self.remove_session(code);
        Ok(())
    }

    pub fn forward_to_page(&self, code: &str, mut payload: Vec<u8>) -> RemoteDebugForwardResult {
        if payload.len() > REMOTE_DEBUG_MAX_MESSAGE_BYTES {
            return RemoteDebugForwardResult::Oversized;
        }
        let Ok(mut session) = self.session_mut(code) else {
            return RemoteDebugForwardResult::Unavailable;
        };
        if let Some(tx) = session.page_tx.clone() {
            match tx.try_send(payload) {
                Ok(()) => return RemoteDebugForwardResult::Delivered,
                Err(mpsc::error::TrySendError::Closed(returned)) => {
                    payload = returned;
                    tracing::warn!(
                        relay = %remote_debug_relay_label(code),
                        "remote debug page channel was stale while forwarding operator payload"
                    );
                    session.page_tx = None;
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(
                        relay = %remote_debug_relay_label(code),
                        capacity = REMOTE_DEBUG_CHANNEL_CAPACITY,
                        "remote debug page channel full; disconnecting slow peer"
                    );
                    session.page_tx = None;
                    return RemoteDebugForwardResult::SlowPeer;
                }
            }
        }
        let Some((operator_generation, _)) = session.operator_tx.as_ref() else {
            return RemoteDebugForwardResult::Unavailable;
        };
        if !session.page_attached_once {
            tracing::debug!(
                relay = %remote_debug_relay_label(code),
                "remote debug did not buffer operator hello before first page attach"
            );
            return RemoteDebugForwardResult::Unavailable;
        }
        if payload.len() > PENDING_OPERATOR_HELLO_MAX_BYTES {
            tracing::warn!(
                relay = %remote_debug_relay_label(code),
                bytes = payload.len(),
                limit = PENDING_OPERATOR_HELLO_MAX_BYTES,
                "remote debug operator hello too large to buffer during page reconnect"
            );
            return RemoteDebugForwardResult::Unavailable;
        }
        if remote_debug_is_operator_hello(&payload) {
            let operator_generation = *operator_generation;
            tracing::debug!(
                relay = %remote_debug_relay_label(code),
                bytes = payload.len(),
                operator_generation,
                "remote debug buffered operator hello until page reattaches"
            );
            session.pending_operator_hello = Some(PendingOperatorHello {
                operator_generation,
                payload,
            });
        } else {
            tracing::debug!(
                relay = %remote_debug_relay_label(code),
                bytes = payload.len(),
                "remote debug did not buffer non-hello operator payload during page reconnect"
            );
        }
        RemoteDebugForwardResult::Unavailable
    }

    pub fn forward_to_operator(&self, code: &str, payload: Vec<u8>) -> RemoteDebugForwardResult {
        if payload.len() > REMOTE_DEBUG_MAX_MESSAGE_BYTES {
            return RemoteDebugForwardResult::Oversized;
        }
        let Ok(mut session) = self.session_mut(code) else {
            return RemoteDebugForwardResult::Unavailable;
        };
        let Some(tx) = session
            .operator_tx
            .as_ref()
            .map(|(_, sender)| sender.clone())
        else {
            return RemoteDebugForwardResult::Unavailable;
        };
        match tx.try_send(payload) {
            Ok(()) => RemoteDebugForwardResult::Delivered,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                session.operator_tx = None;
                RemoteDebugForwardResult::Unavailable
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    relay = %remote_debug_relay_label(code),
                    capacity = REMOTE_DEBUG_CHANNEL_CAPACITY,
                    "remote debug operator channel full; disconnecting slow peer"
                );
                session.operator_tx = None;
                RemoteDebugForwardResult::SlowPeer
            }
        }
    }

    pub fn detach_page(&self, code: &str) {
        if let Some(mut session) = self.sessions.get_mut(code) {
            session.page_tx = None;
        }
    }

    pub fn detach_operator(&self, code: &str, generation: u64) {
        if let Some(mut session) = self.sessions.get_mut(code) {
            if session
                .operator_tx
                .as_ref()
                .is_some_and(|(current, _)| *current == generation)
            {
                session.operator_tx = None;
            }
            if session
                .pending_operator_hello
                .as_ref()
                .is_some_and(|pending| pending.operator_generation == generation)
            {
                session.pending_operator_hello = None;
            }
        }
    }
}

/// Drop expired timestamps from every per-IP bucket, removing buckets that
/// end up empty. Called every time the limiter mutex is acquired so that a
/// long-running omts under public-facing IP churn never accumulates buckets
/// for one-shot stale callers — the codex P3 finding.
///
/// Cost: O(total entries across all buckets), bounded by
/// `(unique IPs in window) × REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP`. Under a
/// distributed brute-force burst this is the same order as the work the
/// limiter is already gating, so the sweep does not change asymptotic cost.
fn prune_expired_attach_buckets(map: &mut HashMap<String, VecDeque<Instant>>, now: Instant) {
    map.retain(|_ip, window| {
        while window
            .front()
            .is_some_and(|t| now.duration_since(*t) > REMOTE_DEBUG_FAILED_ATTACH_WINDOW)
        {
            window.pop_front();
        }
        !window.is_empty()
    });
}

fn remote_debug_is_operator_hello(payload: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return false;
    };
    value.get("kind").and_then(|v| v.as_str()) == Some("hello")
        && value.get("role").and_then(|v| v.as_str()) == Some("operator")
        && value
            .get("pub")
            .and_then(|v| v.as_str())
            .is_some_and(|pubkey| !pubkey.is_empty())
}

fn remote_debug_relay_label(code: &str) -> String {
    let prefix: String = code.chars().take(4).collect();
    format!("{prefix}...")
}

pub async fn handle_debug_page_ws(
    hub: Arc<RemoteDebugHub>,
    socket: WebSocket,
    code: String,
    page_token: String,
) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(REMOTE_DEBUG_CHANNEL_CAPACITY);
    match hub.attach_page(&code, &page_token, tx) {
        Ok(()) => {
            tracing::info!(
                relay = %remote_debug_relay_label(&code),
                "remote debug page attached"
            );
        }
        Err(err) => {
            tracing::warn!(
                relay = %remote_debug_relay_label(&code),
                ?err,
                "remote debug page attach rejected"
            );
            let _ = sink.close().await;
            return;
        }
    }

    let Ok(mut read_revoked) = hub.subscribe_revocation(&code) else {
        let _ = sink.close().await;
        hub.detach_page(&code);
        return;
    };
    let mut write_revoked = read_revoked.clone();

    let write_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = write_revoked.changed() => {
                    if changed.is_err() || *write_revoked.borrow() {
                        break;
                    }
                }
                payload = rx.recv() => {
                    let Some(payload) = payload else { break };
                    if sink.send(Message::Binary(payload.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = sink.send(Message::Close(None)).await;
        let _ = sink.close().await;
    });

    let mut revoked = false;
    loop {
        let msg = tokio::select! {
            changed = read_revoked.changed() => {
                if changed.is_err() || *read_revoked.borrow() {
                    revoked = true;
                    break;
                }
                continue;
            }
            msg = stream.next() => msg,
        };
        let Some(Ok(msg)) = msg else { break };
        match msg {
            Message::Binary(payload) => match hub.forward_to_operator(&code, payload.to_vec()) {
                RemoteDebugForwardResult::SlowPeer => break,
                RemoteDebugForwardResult::Oversized => {
                    tracing::warn!(
                        relay = %remote_debug_relay_label(&code),
                        bytes = payload.len(),
                        limit = REMOTE_DEBUG_MAX_MESSAGE_BYTES,
                        "remote debug page payload exceeds limit"
                    );
                    break;
                }
                RemoteDebugForwardResult::Delivered | RemoteDebugForwardResult::Unavailable => {}
            },
            Message::Close(_) => break,
            _ => {}
        }
    }
    tracing::info!(
        relay = %remote_debug_relay_label(&code),
        "remote debug page detached"
    );
    hub.detach_page(&code);
    let mut write_task = write_task;
    if revoked {
        if tokio::time::timeout(Duration::from_secs(1), &mut write_task)
            .await
            .is_err()
        {
            write_task.abort();
            let _ = write_task.await;
        }
    } else {
        write_task.abort();
        let _ = write_task.await;
    }
}

pub async fn handle_debug_operator_ws(
    hub: Arc<RemoteDebugHub>,
    socket: WebSocket,
    code: String,
    peer_ip: String,
) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(REMOTE_DEBUG_CHANNEL_CAPACITY);
    let Ok(generation) = hub.attach_operator(&code, tx, &peer_ip) else {
        // DEBUG here, not WARN: attach_operator already WARNs when the
        // per-IP failure threshold trips — logging the rejection here too
        // meant two lines per rejected attach (#239 review round 2).
        tracing::debug!(
            relay = %remote_debug_relay_label(&code),
            peer_ip = %peer_ip,
            "remote debug operator attach rejected"
        );
        let _ = sink.close().await;
        return;
    };
    let Ok(mut read_revoked) = hub.subscribe_revocation(&code) else {
        let _ = sink.close().await;
        hub.detach_operator(&code, generation);
        return;
    };
    let mut write_revoked = read_revoked.clone();
    tracing::info!(
        relay = %remote_debug_relay_label(&code),
        generation,
        "remote debug operator attached"
    );

    let write_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = write_revoked.changed() => {
                    if changed.is_err() || *write_revoked.borrow() {
                        break;
                    }
                }
                payload = rx.recv() => {
                    let Some(payload) = payload else { break };
                    if sink.send(Message::Binary(payload.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = sink.send(Message::Close(None)).await;
        let _ = sink.close().await;
    });

    let mut revoked = false;
    loop {
        let msg = tokio::select! {
            changed = read_revoked.changed() => {
                if changed.is_err() || *read_revoked.borrow() {
                    revoked = true;
                    break;
                }
                continue;
            }
            msg = stream.next() => msg,
        };
        let Some(Ok(msg)) = msg else { break };
        match msg {
            Message::Binary(payload) => match hub.forward_to_page(&code, payload.to_vec()) {
                RemoteDebugForwardResult::Delivered => {}
                RemoteDebugForwardResult::Unavailable => {
                    tracing::debug!(
                        relay = %remote_debug_relay_label(&code),
                        generation,
                        "remote debug operator payload not delivered immediately"
                    );
                }
                RemoteDebugForwardResult::SlowPeer => break,
                RemoteDebugForwardResult::Oversized => {
                    tracing::warn!(
                        relay = %remote_debug_relay_label(&code),
                        generation,
                        bytes = payload.len(),
                        limit = REMOTE_DEBUG_MAX_MESSAGE_BYTES,
                        "remote debug operator payload exceeds limit"
                    );
                    break;
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }
    tracing::info!(
        relay = %remote_debug_relay_label(&code),
        generation,
        "remote debug operator detached"
    );
    hub.detach_operator(&code, generation);
    let mut write_task = write_task;
    if revoked {
        if tokio::time::timeout(Duration::from_secs(1), &mut write_task)
            .await
            .is_err()
        {
            write_task.abort();
            let _ = write_task.await;
        }
    } else {
        write_task.abort();
        let _ = write_task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_forwards_opaque_bytes_without_parsing() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (page_tx, mut page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        let (op_tx, mut op_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);

        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();
        hub.attach_operator(&session.code, op_tx, "").unwrap();

        let operator_payload = vec![0, 159, 146, 150, 255];
        assert_eq!(
            hub.forward_to_page(&session.code, operator_payload.clone()),
            RemoteDebugForwardResult::Delivered
        );
        assert_eq!(page_rx.try_recv().unwrap(), operator_payload);

        let page_payload = br#"{"ciphertext":"not-json-to-omts"}"#.to_vec();
        assert_eq!(
            hub.forward_to_operator(&session.code, page_payload.clone()),
            RemoteDebugForwardResult::Delivered
        );
        assert_eq!(op_rx.try_recv().unwrap(), page_payload);
    }

    #[test]
    fn queue_full_disconnects_and_drops_the_slow_page_sender() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (page_tx, _page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();

        for index in 0..REMOTE_DEBUG_CHANNEL_CAPACITY {
            assert_eq!(
                hub.forward_to_page(&session.code, vec![index as u8]),
                RemoteDebugForwardResult::Delivered
            );
        }
        assert_eq!(
            hub.forward_to_page(&session.code, vec![0xff]),
            RemoteDebugForwardResult::SlowPeer
        );
        assert_eq!(
            hub.forward_to_page(&session.code, vec![0xfe]),
            RemoteDebugForwardResult::Unavailable,
            "the full sender must be removed so queued memory can be released"
        );
    }

    #[test]
    fn queue_full_disconnects_and_drops_the_slow_operator_sender() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (operator_tx, _operator_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, operator_tx, "").unwrap();

        for index in 0..REMOTE_DEBUG_CHANNEL_CAPACITY {
            assert_eq!(
                hub.forward_to_operator(&session.code, vec![index as u8]),
                RemoteDebugForwardResult::Delivered
            );
        }
        assert_eq!(
            hub.forward_to_operator(&session.code, vec![0xff]),
            RemoteDebugForwardResult::SlowPeer
        );
        assert_eq!(
            hub.forward_to_operator(&session.code, vec![0xfe]),
            RemoteDebugForwardResult::Unavailable,
            "the full sender must be removed so queued memory can be released"
        );
    }

    #[test]
    fn oversized_payloads_are_rejected_before_queueing() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (page_tx, mut page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();
        let oversized = vec![0u8; REMOTE_DEBUG_MAX_MESSAGE_BYTES + 1];

        assert_eq!(
            hub.forward_to_page(&session.code, oversized),
            RemoteDebugForwardResult::Oversized
        );
        assert!(page_rx.try_recv().is_err());
    }

    #[test]
    fn session_creation_enforces_per_user_and_global_limits() {
        let per_user_hub = RemoteDebugHub::new(Duration::from_secs(60));
        for _ in 0..REMOTE_DEBUG_MAX_SESSIONS_PER_USER {
            per_user_hub.create_session_for_user("user-a").unwrap();
        }
        assert!(matches!(
            per_user_hub.create_session_for_user("user-a"),
            Err(RemoteDebugCreateError::CapacityExceeded)
        ));
        assert!(per_user_hub.create_session_for_user("user-b").is_ok());

        let global_hub = RemoteDebugHub::new(Duration::from_secs(60));
        for index in 0..REMOTE_DEBUG_MAX_SESSIONS_GLOBAL {
            global_hub
                .create_session_for_user(&format!("user-{index}"))
                .unwrap();
        }
        assert!(matches!(
            global_hub.create_session_for_user("one-too-many"),
            Err(RemoteDebugCreateError::CapacityExceeded)
        ));
    }

    #[test]
    fn removing_user_sessions_drops_only_that_users_channels() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let first = hub.create_session_for_user("user-a").unwrap();
        let second = hub.create_session_for_user("user-a").unwrap();
        let other = hub.create_session_for_user("user-b").unwrap();
        let (first_tx, mut first_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&first.code, &first.page_token, first_tx)
            .unwrap();

        assert_eq!(hub.remove_sessions_for_user("user-a"), 2);
        assert!(matches!(
            first_rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert_eq!(
            hub.attach_page(&second.code, &second.page_token, tx),
            Err(RemoteDebugAttachError::NotFound)
        );
        let (other_tx, _other_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert!(hub
            .attach_page(&other.code, &other.page_token, other_tx)
            .is_ok());
    }

    #[test]
    fn expired_sessions_do_not_consume_user_quota() {
        let hub = RemoteDebugHub::new(Duration::from_millis(1));
        for _ in 0..REMOTE_DEBUG_MAX_SESSIONS_PER_USER {
            hub.create_session_for_user("user-a").unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
        assert!(hub.create_session_for_user("user-a").is_ok());
    }

    #[test]
    fn release_session_frees_quota_and_is_idempotent() {
        let hub = RemoteDebugHub::new(Duration::from_secs(600));
        let created: Vec<_> = (0..REMOTE_DEBUG_MAX_SESSIONS_PER_USER)
            .map(|_| hub.create_session_for_user("user-a").unwrap())
            .collect();
        assert!(matches!(
            hub.create_session_for_user("user-a"),
            Err(RemoteDebugCreateError::CapacityExceeded)
        ));

        // Wrong page token: rejected, quota untouched.
        assert_eq!(
            hub.release_session(&created[0].code, "wrong-token"),
            Err(RemoteDebugAttachError::InvalidPageToken)
        );
        assert!(matches!(
            hub.create_session_for_user("user-a"),
            Err(RemoteDebugCreateError::CapacityExceeded)
        ));

        // Right token: quota freed at once. Re-releasing the same code and
        // releasing a missing code both stay successes (idempotent).
        hub.release_session(&created[0].code, &created[0].page_token)
            .unwrap();
        hub.release_session(&created[0].code, &created[0].page_token)
            .unwrap();
        hub.release_session("NO-SUCH-CODE", "any").unwrap();
        assert!(hub.create_session_for_user("user-a").is_ok());
    }

    #[test]
    fn release_session_treats_expired_as_released() {
        let hub = RemoteDebugHub::new(Duration::from_millis(1));
        let created = hub.create_session_for_user("user-a").unwrap();
        std::thread::sleep(Duration::from_millis(10));
        hub.release_session(&created.code, &created.page_token)
            .unwrap();
    }

    #[test]
    fn page_attach_requires_page_token() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);

        assert_eq!(
            hub.attach_page(&session.code, "wrong-token", tx),
            Err(RemoteDebugAttachError::InvalidPageToken)
        );
    }

    #[test]
    fn operator_hello_before_first_page_attach_is_not_buffered() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (op_tx, _op_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, op_tx, "").unwrap();
        let operator_hello = operator_hello_payload("operator-pub");

        assert_eq!(
            hub.forward_to_page(&session.code, operator_hello),
            RemoteDebugForwardResult::Unavailable
        );

        let (page_tx, mut page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();

        assert!(
            page_rx.try_recv().is_err(),
            "operator hello before the first page attach must not be buffered"
        );
    }

    #[test]
    fn operator_hello_during_page_gap_is_delivered_when_page_reattaches() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (page_tx, page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();
        drop(page_rx);
        let (op_tx, _op_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, op_tx, "").unwrap();

        let operator_hello = operator_hello_payload("operator-pub");
        assert_eq!(
            hub.forward_to_page(&session.code, operator_hello.clone()),
            RemoteDebugForwardResult::Unavailable
        );

        let (page_tx, mut page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();

        assert_eq!(page_rx.try_recv().unwrap(), operator_hello);
    }

    #[test]
    fn non_hello_operator_payload_during_page_gap_is_not_buffered() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (page_tx, page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();
        drop(page_rx);
        let (op_tx, _op_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, op_tx, "").unwrap();

        assert_eq!(
            hub.forward_to_page(&session.code, vec![0, 1, 2, 3]),
            RemoteDebugForwardResult::Unavailable
        );

        let (page_tx, mut page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();

        assert!(
            page_rx.try_recv().is_err(),
            "non-hello operator payloads must not be buffered"
        );
    }

    #[test]
    fn oversized_operator_hello_during_page_gap_is_not_buffered() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (page_tx, page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();
        drop(page_rx);
        let (op_tx, _op_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, op_tx, "").unwrap();

        let operator_hello = operator_hello_payload(&"A".repeat(5000));
        assert_eq!(
            hub.forward_to_page(&session.code, operator_hello),
            RemoteDebugForwardResult::Unavailable
        );

        let (page_tx, mut page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();

        assert!(
            page_rx.try_recv().is_err(),
            "oversized operator hello must not be buffered"
        );
    }

    #[test]
    fn operator_hello_after_code_expiry_is_not_buffered() {
        let hub = RemoteDebugHub::new(Duration::from_millis(1));
        let session = hub.create_session();
        let (page_tx, page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_page(&session.code, &session.page_token, page_tx)
            .unwrap();
        drop(page_rx);
        let (op_tx, _op_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, op_tx, "").unwrap();

        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(
            hub.forward_to_page(&session.code, operator_hello_payload("operator-pub")),
            RemoteDebugForwardResult::Unavailable
        );

        let (page_tx, _page_rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert_eq!(
            hub.attach_page(&session.code, &session.page_token, page_tx),
            Err(RemoteDebugAttachError::NotFound)
        );
    }

    #[test]
    fn replaces_operator_before_code_expiry() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        let (tx1, mut rx1) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        let (tx2, mut rx2) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);

        let first = hub.attach_operator(&session.code, tx1, "").unwrap();
        let second = hub.attach_operator(&session.code, tx2, "").unwrap();
        assert_ne!(first, second);

        let payload = b"new operator only".to_vec();
        assert_eq!(
            hub.forward_to_operator(&session.code, payload.clone()),
            RemoteDebugForwardResult::Delivered
        );
        assert!(rx1.try_recv().is_err());
        assert_eq!(rx2.try_recv().unwrap(), payload);

        hub.detach_operator(&session.code, first);
        let payload_after_stale_detach = b"still current".to_vec();
        assert_eq!(
            hub.forward_to_operator(&session.code, payload_after_stale_detach.clone()),
            RemoteDebugForwardResult::Delivered
        );
        assert_eq!(rx2.try_recv().unwrap(), payload_after_stale_detach);
    }

    #[test]
    fn extend_session_requires_matching_page_token_and_updates_ttl() {
        let hub = RemoteDebugHub::new(Duration::from_millis(20));
        let session = hub.create_session();

        assert_eq!(
            hub.extend_session(&session.code, "wrong-token", Duration::from_secs(600)),
            Err(RemoteDebugAttachError::InvalidPageToken)
        );
        let ttl = hub
            .extend_session(&session.code, &session.page_token, Duration::from_secs(600))
            .expect("matching page token extends session");
        assert!(ttl >= Duration::from_secs(600));
    }

    #[test]
    fn extend_session_caps_total_ttl() {
        // Repeated valid extends must not push the absolute budget past
        // REMOTE_DEBUG_MAX_TOTAL_TTL (round-4 note: additive renewal used
        // to bound nothing). Uses multi-hour TTLs so session expiry can
        // never race the test; asserts the internal budget directly (the
        // returned remaining value could also "pass" if extends stopped
        // applying at all).
        let hub = RemoteDebugHub::new(Duration::from_secs(600));
        let session = hub.create_session();

        // 600 (initial) + 11×600 = 7200 lands exactly on the cap…
        for _ in 0..11 {
            hub.extend_session(&session.code, &session.page_token, Duration::from_secs(600))
                .expect("matching page token extends session");
        }
        let budget = hub.sessions.get(&session.code).expect("session alive").ttl;
        assert_eq!(
            budget, REMOTE_DEBUG_MAX_TOTAL_TTL,
            "renewals must accumulate up to the cap"
        );

        // …and a further extend must not grow past it (7000+600 → 7200
        // clamp on an over-cap start).
        hub.extend_session(&session.code, &session.page_token, Duration::from_secs(600))
            .expect("matching page token extends session");
        let budget = hub.sessions.get(&session.code).expect("session alive").ttl;
        assert_eq!(
            budget, REMOTE_DEBUG_MAX_TOTAL_TTL,
            "extend must not grow the budget beyond the cap"
        );

        // A hub whose initial TTL already exceeds the cap clamps on the
        // first renewal.
        let hub = RemoteDebugHub::new(Duration::from_secs(7000));
        let session = hub.create_session();
        hub.extend_session(&session.code, &session.page_token, Duration::from_secs(600))
            .expect("matching page token extends session");
        let budget = hub.sessions.get(&session.code).expect("session alive").ttl;
        assert_eq!(budget, REMOTE_DEBUG_MAX_TOTAL_TTL);
    }

    fn operator_hello_payload(pubkey: &str) -> Vec<u8> {
        serde_json::json!({
            "kind": "hello",
            "role": "operator",
            "pub": pubkey,
        })
        .to_string()
        .into_bytes()
    }

    // -----------------------------------------------------------------------
    // Brute-force defense (Vuln #2 regression tests).
    //
    // Two-layer defense for the operator authorization code:
    //   1. Code length is REMOTE_DEBUG_CODE_LEN base62 chars (~95 bits) so
    //      blind brute force is infeasible at the entropy level. A regression
    //      test pins this so future tweaks cannot silently shorten it.
    //   2. Per-IP sliding-window rate limit on `attach_operator` failures.
    //      Charges the IP that made the bad guess — never another operator's
    //      legitimate session, so the limiter can't be turned into a DoS
    //      against unrelated sessions.
    // -----------------------------------------------------------------------

    #[test]
    fn generated_code_has_brute_force_resistant_length() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();
        assert_eq!(
            session.code.len(),
            REMOTE_DEBUG_CODE_LEN,
            "operator code length must match the constant — shortening regresses brute-force resistance"
        );
        assert!(
            session.code.chars().all(|c| c.is_ascii_alphanumeric()),
            "operator code must remain base62 (human-shareable, unambiguous in QR/scrub paste)"
        );
    }

    #[test]
    fn attach_operator_failures_lock_out_only_the_offending_ip() {
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let victim_session = hub.create_session();

        // Saturate the per-IP failure window from one source.
        for _ in 0..REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP {
            let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
            assert_eq!(
                hub.attach_operator("WRONGCODEIGNORED", tx, "10.0.0.42"),
                Err(RemoteDebugAttachError::NotFound)
            );
        }

        // The next attempt from the same IP is rejected as RateLimited even
        // if the code happens to be correct — the IP is locked, not the
        // session.
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert_eq!(
            hub.attach_operator(&victim_session.code, tx, "10.0.0.42"),
            Err(RemoteDebugAttachError::RateLimited)
        );

        // Critically: the legitimate session is untouched. A different IP
        // (the real operator) can still attach with the real code. This is
        // the regression that the v1 per-session-destroy fix introduced — a
        // stranger's wrong guesses must never DoS unrelated sessions.
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert!(
            hub.attach_operator(&victim_session.code, tx, "10.0.0.99")
                .is_ok(),
            "rate limit must be per-IP; an unrelated operator's IP must remain unaffected"
        );
    }

    #[test]
    fn attach_operator_success_refunds_one_slot_to_offending_ip() {
        // The success path refunds a single pre-charged failure slot — NOT
        // the entire window. This is intentional: the attacker who sneaks a
        // hit shouldn't be able to wipe their failure history on each
        // attempt. A legitimate operator who typo'd once and then succeeded
        // should still get one slot back.
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();

        // Burn (threshold - 1) failures, then succeed.
        for _ in 0..(REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP - 1) {
            let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
            let _ = hub.attach_operator("WRONGCODEIGNORED", tx, "10.0.0.7");
        }
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        hub.attach_operator(&session.code, tx, "10.0.0.7")
            .expect("legitimate attach succeeds while counter is sub-threshold");

        // Post-refund window holds (threshold - 1) entries — exactly one
        // additional failure can be charged before the limiter slams shut.
        // (Sequence: 4 failures + success refund leaves 4 in the window,
        // plus the next failure makes 5 = threshold; the one after sees
        // len >= threshold and is rejected.)
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert_eq!(
            hub.attach_operator("WRONGCODEIGNORED", tx, "10.0.0.7"),
            Err(RemoteDebugAttachError::NotFound),
            "the refunded slot must be reusable for one more failure attempt"
        );
        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert_eq!(
            hub.attach_operator("WRONGCODEIGNORED", tx, "10.0.0.7"),
            Err(RemoteDebugAttachError::RateLimited),
            "after the refund slot is consumed, additional failures must be rate-limited"
        );
    }

    #[test]
    fn concurrent_attaches_from_one_ip_cannot_exceed_threshold() {
        // Codex P2 regression: the prior split between
        // `attach_attempt_allowed` and `record_attach_failure` could be
        // bypassed by a concurrent burst — every task could read "below
        // threshold" before any of them charged. The combined atomic
        // try_charge path closes that race; this test pins it by spawning
        // many threads that race to attach with a wrong code and asserting
        // the IP is at exactly the threshold afterwards.
        use std::sync::Arc;
        use std::thread;

        let hub = Arc::new(RemoteDebugHub::new(Duration::from_secs(60)));
        let n_threads = REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP * 4;
        let mut handles = Vec::with_capacity(n_threads);
        for _ in 0..n_threads {
            let hub = Arc::clone(&hub);
            handles.push(thread::spawn(move || {
                let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
                hub.attach_operator("WRONGCODEIGNORED", tx, "10.0.0.55")
            }));
        }
        let mut not_found = 0usize;
        let mut rate_limited = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Err(RemoteDebugAttachError::NotFound) => not_found += 1,
                Err(RemoteDebugAttachError::RateLimited) => rate_limited += 1,
                other => panic!("unexpected attach result: {other:?}"),
            }
        }
        assert_eq!(
            not_found, REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP,
            "exactly the threshold count of attempts may consume a slot before the limit slams shut"
        );
        assert_eq!(
            rate_limited,
            n_threads - REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP,
            "every attempt past the threshold must be RateLimited even under concurrent burst"
        );
    }

    #[test]
    fn periodic_prune_clears_stale_buckets_without_touching_hot_path() {
        // Codex P3 regression: per-IP buckets used to leak for the omts
        // process lifetime if the offending IP never returned. The hot path
        // intentionally trims only the calling bucket (codex round-3 P2 —
        // global O(N) sweep on every attempt was a CPU-DoS), so global
        // eviction lives on the periodic cleanup tick (`main.rs`).

        // Direct unit test of the prune helper since reaching into a hub's
        // private state would just re-test the same code via more tape.
        let mut map: HashMap<String, VecDeque<Instant>> = HashMap::new();
        let long_ago = Instant::now() - REMOTE_DEBUG_FAILED_ATTACH_WINDOW - Duration::from_secs(1);
        for i in 0..50 {
            let mut window = VecDeque::new();
            window.push_back(long_ago);
            map.insert(format!("10.{i}.0.1"), window);
        }
        let mut fresh = VecDeque::new();
        fresh.push_back(Instant::now());
        map.insert("10.99.99.99".into(), fresh);

        prune_expired_attach_buckets(&mut map, Instant::now());

        assert_eq!(
            map.len(),
            1,
            "periodic prune must drop expired buckets globally"
        );
        assert!(
            map.contains_key("10.99.99.99"),
            "in-window bucket must survive the periodic prune"
        );
    }

    #[test]
    fn prune_attach_failures_is_callable_on_hub() {
        // Smoke check that the public hook the cleanup tick relies on
        // exists and operates without panicking. Acquire-and-release the
        // limiter mutex once so this also acts as a regression for any
        // future change that accidentally takes a self-recursive lock.
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        for i in 0..3 {
            let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
            let _ = hub.attach_operator("WRONGCODEIGNORED", tx, &format!("10.0.0.{i}"));
        }
        hub.prune_attach_failures();
    }

    #[test]
    fn empty_peer_ip_bypasses_rate_limit_for_test_harnesses() {
        // Internal call sites that cannot synthesize a peer IP (unit tests,
        // future internal RPC) pass an empty string. The rate limiter must
        // skip in that case rather than refuse all attaches outright; the
        // network-facing WS handler always supplies a real IP.
        let hub = RemoteDebugHub::new(Duration::from_secs(60));
        let session = hub.create_session();

        for _ in 0..(REMOTE_DEBUG_MAX_FAILED_ATTACH_PER_IP * 3) {
            let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
            let _ = hub.attach_operator("WRONGCODEIGNORED", tx, "");
        }

        let (tx, _rx) = mpsc::channel(REMOTE_DEBUG_CHANNEL_CAPACITY);
        assert!(
            hub.attach_operator(&session.code, tx, "").is_ok(),
            "empty peer IP must bypass the rate limit (test/internal use)"
        );
    }
}
