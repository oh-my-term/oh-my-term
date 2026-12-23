//! Built-in Tailscale DERP v2 & IP-DERP server for `omts` (v5.4.0).
//!
//! Wire-compatible with Tailscale `derper` and `omt-p2p::derp::DerpClient`.
//! Supports two deployment shapes:
//! 1. Standard HTTPS DERP mounted on the main `omts` HTTP router (`GET /derp`
//!    with `Upgrade: DERP`), sharing the host domain / nginx TLS and `omts`'s
//!    built-in STUN responder.
//! 2. Standalone IP-DERP TLS listener (`--derp-listen 0.0.0.0:3443`) using an
//!    auto-generated self-signed ECDSA P-256 certificate with a logged SHA-256
//!    pin (`cert_sha256`), enabling bare-IP deployments without a formal CA cert.
//!
//! Access control policies (`--derp-policy`):
//! - `account` (default): only registered `omtc` / `omtn` Curve25519 node keys
//!   bound to an active `omts` user are admitted, and packet routing is strictly
//!   isolated to peers belonging to the SAME `user_id`.
//! - `token`: requires a configured shared secret (`--derp-token`), verified in
//!   constant time via `X-OMT-Derp-Token` / `Authorization: Bearer` header or
//!   the DERP `client_info.token` JSON field.
//! - `public`: open DERP relay compatible with `derper --verify-clients=false`,
//!   guarded by global and per-IP connection limits.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dashmap::DashMap;
use poly1305::{universal_hash::KeyInit as _, Poly1305};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use x25519_dalek::{PublicKey, StaticSecret};

mod allowlist;
mod tls;
use tls::build_self_signed_ip_derp_tls;

const DERP_MAGIC: &[u8; 8] = b"DERP\xf0\x9f\x94\x91";
const FRAME_SERVER_KEY: u8 = 0x01;
const FRAME_CLIENT_INFO: u8 = 0x02;
const FRAME_SERVER_INFO: u8 = 0x03;
const FRAME_SEND_PACKET: u8 = 0x04;
const FRAME_RECV_PACKET: u8 = 0x05;
const FRAME_KEEP_ALIVE: u8 = 0x06;
const FRAME_NOTE_PREFERRED: u8 = 0x07;
const FRAME_PEER_GONE: u8 = 0x08;
const FRAME_PING: u8 = 0x12;
const FRAME_PONG: u8 = 0x13;

const MAX_DERP_FRAME_LEN: usize = 256 * 1024;
const MAX_PACKET_PAYLOAD: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_READ_TIMEOUT: Duration = Duration::from_secs(180);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(55);
const ACCOUNT_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
const PEER_OUTBOUND_QUEUE: usize = 256;
const MAX_DERP_NODES_PER_USER: usize = 64;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DerpAccessPolicy {
    Account,
    Token,
    Public,
}

impl DerpAccessPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            DerpAccessPolicy::Account => "account",
            DerpAccessPolicy::Token => "token",
            DerpAccessPolicy::Public => "public",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "account" => Ok(DerpAccessPolicy::Account),
            "token" => Ok(DerpAccessPolicy::Token),
            "public" => Ok(DerpAccessPolicy::Public),
            other => Err(format!(
                "invalid --derp-policy {other:?} (expected: account, token, or public)"
            )),
        }
    }
}

const OMTD_MAGIC: &[u8; 4] = b"OMTD";
const OMTD_HEADER_LEN: usize = 16;
const OMTD_KIND_OPEN: u8 = 1;
const OMTD_KIND_OPEN_ACK: u8 = 2;
const OMTD_KIND_DATA: u8 = 3;
const OMTD_KIND_CLOSE: u8 = 4;
const OMTD_KIND_P2P_SIGNAL: u8 = 5;
const OMTD_KIND_SWITCH_P2P: u8 = 6;
/// Maximum handshake bytes allowed per OMTD stream on a punch-only (`no_relay`)
/// DERP server (enough for WS Upgrade + E2E visitor auth before P2P punch).
const PUNCH_ONLY_MAX_HANDSHAKE_BYTES: usize = 48 * 1024;
const PUNCH_ONLY_MAX_HANDSHAKE_AGE: Duration = Duration::from_secs(15);
const PUNCH_ONLY_MAX_SIGNAL_PACKET_BYTES: usize = 16 * 1024;
const PUNCH_ONLY_CLOSE_REASON: &[u8] = b"punch_only_relay_disabled";

#[derive(Debug, Clone)]
pub struct DerpServerConfig {
    pub enabled: bool,
    pub policy: DerpAccessPolicy,
    pub token: Option<String>,
    pub listen: Option<SocketAddr>,
    pub public_url: Option<String>,
    pub ip_derp: bool,
    pub stun_port: u16,
    pub cert_dir: Option<std::path::PathBuf>,
    /// Punch-only / signaling-only mode: only allows OMTD P2P hole-punching
    /// signaling + tiny initial auth handshake; rejects sustained traffic relay
    /// and non-OMTD third-party WireGuard packets.
    pub no_relay: bool,
    pub max_conns: usize,
    pub max_conns_per_ip: usize,
}

impl Default for DerpServerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            policy: DerpAccessPolicy::Account,
            token: None,
            listen: None,
            public_url: None,
            ip_derp: false,
            stun_port: 0,
            cert_dir: None,
            no_relay: false,
            max_conns: 2048,
            max_conns_per_ip: 64,
        }
    }
}

#[derive(Clone)]
struct PeerHandle {
    conn_id: u64,
    tx: mpsc::Sender<Vec<u8>>,
    owner_user_id: Option<String>,
    owner_device_id: Option<String>,
    cancel_tx: tokio::sync::watch::Sender<bool>,
}

#[derive(Clone)]
struct AllowedNode {
    user_id: String,
    device_id: Option<String>,
    auth_version: u64,
    expires_at: Option<Instant>,
}

const PUNCH_ONLY_MAX_CTRL_PACKETS: u32 = 128;
const PUNCH_ONLY_MAX_TRACKED_STREAMS: usize = 4096;
const PUNCH_ONLY_MAX_STREAMS_PER_SRC: usize = 64;
const PUNCH_ONLY_EXHAUSTED_TOMBSTONE_TTL: Duration = Duration::from_secs(60);
const PUNCH_ONLY_SWEEP_INTERVAL: Duration = Duration::from_secs(5);

type PunchBudgetKey = ([u8; 32], [u8; 32], u32);

enum PunchStreamState {
    Handshaking {
        started: Instant,
        data_bytes: usize,
        ctrl_packets: u32,
        opener: [u8; 32],
        /// First peer that sent `OMTD_KIND_SWITCH_P2P`. Both peers must
        /// receive the other's `SWITCH_P2P` before the stream is retired.
        switch_seen_from: Option<[u8; 32]>,
    },
    Exhausted {
        at: Instant,
        opener: [u8; 32],
    },
}

struct PunchBudgetTable {
    streams: HashMap<PunchBudgetKey, PunchStreamState>,
    src_counts: HashMap<[u8; 32], usize>,
    last_sweep: Instant,
}

impl PunchBudgetTable {
    fn new() -> Self {
        Self {
            streams: HashMap::new(),
            src_counts: HashMap::new(),
            last_sweep: Instant::now(),
        }
    }

    fn sweep_expired(&mut self, now: Instant, force: bool) {
        if !force && now.duration_since(self.last_sweep) < PUNCH_ONLY_SWEEP_INTERVAL {
            return;
        }
        self.last_sweep = now;
        let src_counts = &mut self.src_counts;
        self.streams.retain(|_, state| {
            let keep = match state {
                PunchStreamState::Handshaking { started, .. } => {
                    now.duration_since(*started) <= PUNCH_ONLY_MAX_HANDSHAKE_AGE
                }
                PunchStreamState::Exhausted { at, .. } => {
                    now.duration_since(*at) <= PUNCH_ONLY_EXHAUSTED_TOMBSTONE_TTL
                }
            };
            if !keep {
                let opener = match state {
                    PunchStreamState::Handshaking { opener, .. }
                    | PunchStreamState::Exhausted { opener, .. } => *opener,
                };
                if let Some(c) = src_counts.get_mut(&opener) {
                    *c = c.saturating_sub(1);
                    if *c == 0 {
                        src_counts.remove(&opener);
                    }
                }
            }
            keep
        });
    }
}

pub struct DerpHub {
    server_secret: StaticSecret,
    server_public: PublicKey,
    pub config: DerpServerConfig,
    pub cert_sha256: Option<String>,
    tls_acceptor: Option<tokio_rustls::TlsAcceptor>,
    store: std::sync::OnceLock<Arc<omts_storage::Store>>,
    peers: DashMap<[u8; 32], PeerHandle>,
    allowed_nodes: DashMap<[u8; 32], AllowedNode>,
    relay_allowlist: std::sync::OnceLock<allowlist::Allowlist>,
    /// Per-stream handshake budget tracker when `config.no_relay == true`.
    /// Keyed by `(min(a,b), max(a,b), stream_id)` with global + per-peer caps.
    punch_budgets: std::sync::Mutex<PunchBudgetTable>,
    register_lock: std::sync::Mutex<()>,
    ip_counts: DashMap<IpAddr, usize>,
    total_conns: AtomicUsize,
    next_conn_id: AtomicU64,
}

impl DerpHub {
    pub fn new(config: DerpServerConfig) -> Result<Arc<Self>, String> {
        if config.enabled && config.policy == DerpAccessPolicy::Token {
            let valid = config
                .token
                .as_deref()
                .map(|t| !t.trim().is_empty())
                .unwrap_or(false);
            if !valid {
                return Err(
                    "--derp-policy=token requires a non-empty --derp-token (or OMT_DERP_TOKEN)"
                        .to_string(),
                );
            }
        }
        let mut raw_secret = [0u8; 32];
        rand::Rng::fill_bytes(&mut rand::rng(), &mut raw_secret);
        let server_secret = StaticSecret::from(raw_secret);
        let server_public = PublicKey::from(&server_secret);

        let (tls_acceptor, cert_sha256) = if config.enabled && config.listen.is_some() {
            let (acceptor, sha) = build_self_signed_ip_derp_tls(&config)?;
            (Some(acceptor), Some(sha))
        } else {
            (None, None)
        };

        Ok(Arc::new(Self {
            server_secret,
            server_public,
            config,
            cert_sha256,
            tls_acceptor,
            store: std::sync::OnceLock::new(),
            peers: DashMap::new(),
            allowed_nodes: DashMap::new(),
            relay_allowlist: std::sync::OnceLock::new(),
            punch_budgets: std::sync::Mutex::new(PunchBudgetTable::new()),
            register_lock: std::sync::Mutex::new(()),
            ip_counts: DashMap::new(),
            total_conns: AtomicUsize::new(0),
            next_conn_id: AtomicU64::new(1),
        }))
    }

    pub fn watch_relay_allowlist(self: &Arc<Self>, path: std::path::PathBuf) {
        self.relay_allowlist.get_or_init(Default::default);
        tokio::spawn(allowlist::watch(Arc::downgrade(self), path));
    }

    async fn check_forward(&self, src: [u8; 32], dst: [u8; 32], pkt: &[u8]) -> Result<bool, u32> {
        let Some(list) = self.relay_allowlist.get() else {
            return self.check_punch_only_packet(src, dst, pkt);
        };
        if pkt.len() >= OMTD_HEADER_LEN
            && pkt.starts_with(OMTD_MAGIC)
            && matches!(pkt[4], OMTD_KIND_OPEN..=OMTD_KIND_SWITCH_P2P)
            && list.admit(src, dst, pkt.len()).await
        {
            return Ok(true);
        }
        self.check_punch_only_packet(src, dst, pkt)
    }

    pub fn attach_store(&self, store: Arc<omts_storage::Store>) {
        let _ = self.store.set(store);
    }

    pub fn disabled() -> Arc<Self> {
        Self::new(DerpServerConfig::default()).expect("disabled DerpHub always constructs")
    }

    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn server_public_bytes(&self) -> [u8; 32] {
        *self.server_public.as_bytes()
    }

    /// Register a Curve25519 DERP node key under `user_id` + `auth_version`
    /// (and optional `device_id` for `omtc` device registrations, used under `account` policy).
    pub fn register_node(
        &self,
        user_id: &str,
        auth_version: u64,
        device_id: Option<&str>,
        node_key: [u8; 32],
        ttl: Option<Duration>,
    ) -> Result<(), String> {
        if node_key.iter().all(|&b| b == 0) {
            return Err("invalid zero DERP node key".into());
        }
        let _reg_guard = self.register_lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        // Sweep expired nodes lazily so long-running servers stay bounded.
        self.allowed_nodes
            .retain(|_, v| v.expires_at.map(|exp| exp > now).unwrap_or(true));

        // Refuse hijacking a key currently owned by a different user.
        if let Some(existing) = self.allowed_nodes.get(&node_key) {
            if existing.user_id != user_id {
                return Err("DERP node key already bound to another account".into());
            }
        }

        // Enforce per-user bound (updating an existing key for the same user is always allowed).
        if !self.allowed_nodes.contains_key(&node_key) {
            let owned = self
                .allowed_nodes
                .iter()
                .filter(|entry| entry.value().user_id == user_id)
                .count();
            if owned >= MAX_DERP_NODES_PER_USER {
                // Evict the soonest-expiring INACTIVE transient entry for this user
                // so currently connected peers are never kicked by reconnect churn.
                let oldest = self
                    .allowed_nodes
                    .iter()
                    .filter(|e| {
                        e.value().user_id == user_id
                            && e.value().expires_at.is_some()
                            && !self.peers.contains_key(e.key())
                    })
                    .min_by_key(|e| e.value().expires_at.unwrap())
                    .map(|e| *e.key());
                if let Some(k) = oldest {
                    self.allowed_nodes.remove(&k);
                } else {
                    return Err(format!(
                        "maximum registered DERP nodes ({MAX_DERP_NODES_PER_USER}) reached for user"
                    ));
                }
            }
        }

        self.allowed_nodes.insert(
            node_key,
            AllowedNode {
                user_id: user_id.to_string(),
                device_id: device_id.map(str::to_string),
                auth_version,
                expires_at: ttl.map(|d| now + d),
            },
        );
        Ok(())
    }

    pub fn revoke_user_nodes(&self, user_id: &str) {
        self.allowed_nodes.retain(|_, v| v.user_id != user_id);
        let to_kick: Vec<([u8; 32], u64, tokio::sync::watch::Sender<bool>)> = self
            .peers
            .iter()
            .filter(|e| e.value().owner_user_id.as_deref() == Some(user_id))
            .map(|e| (*e.key(), e.value().conn_id, e.value().cancel_tx.clone()))
            .collect();
        for (k, cid, cancel_tx) in to_kick {
            self.peers.remove_if(&k, |_, cur| {
                cur.conn_id == cid && cur.owner_user_id.as_deref() == Some(user_id)
            });
            let _ = cancel_tx.send(true);
        }
    }

    /// Revoke every DERP node key registered by `device_id` and immediately close
    /// any active DERP connections owned by that device.
    pub fn revoke_device_nodes(&self, device_id: &str) {
        self.allowed_nodes
            .retain(|_, v| v.device_id.as_deref() != Some(device_id));
        let to_kick: Vec<([u8; 32], u64, tokio::sync::watch::Sender<bool>)> = self
            .peers
            .iter()
            .filter(|e| e.value().owner_device_id.as_deref() == Some(device_id))
            .map(|e| (*e.key(), e.value().conn_id, e.value().cancel_tx.clone()))
            .collect();
        for (k, cid, cancel_tx) in to_kick {
            self.peers.remove_if(&k, |_, cur| {
                cur.conn_id == cid && cur.owner_device_id.as_deref() == Some(device_id)
            });
            let _ = cancel_tx.send(true);
        }
    }

    /// Build advertised DERP server descriptors.
    /// Emits ONE canonical endpoint per `DerpHub` so `omtc` never dials two URLs
    /// backed by the same hub with the same node key and self-evicts its own
    /// connection:
    /// - If `--derp-public-url` is explicitly set: advertise that URL; attach
    ///   `cert_sha256` ONLY when `--derp-ip-mode` is true and a standalone cert exists.
    /// - Else if `--derp-listen` is configured: advertise the standalone IP-DERP
    ///   listener (`ip_derp: true` + `cert_sha256`).
    /// - Else: advertise the main-router HTTPS `/derp` endpoint (`ip_derp: false`,
    ///   NO self-signed `cert_sha256`).
    pub fn advertised_server_specs(&self, fallback_base_url: Option<&str>) -> Vec<serde_json::Value> {
        if !self.config.enabled {
            return Vec::new();
        }
        let explicit_url = self
            .config
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(explicit) = explicit_url {
            let is_ip_derp = self.config.ip_derp;
            let mut spec = serde_json::json!({
                "url": explicit,
                "ip_derp": is_ip_derp,
            });
            if self.config.stun_port > 0 {
                spec["stun_port"] = serde_json::json!(self.config.stun_port);
            }
            if is_ip_derp {
                if let Some(ref pin) = self.cert_sha256 {
                    spec["cert_sha256"] = serde_json::json!(pin);
                }
            }
            return vec![spec];
        }

        if let Some(listen) = self.config.listen {
            let standalone_host = if !listen.ip().is_unspecified() {
                Some(match listen.ip() {
                    IpAddr::V4(v4) => v4.to_string(),
                    IpAddr::V6(v6) => format!("[{v6}]"),
                })
            } else {
                fallback_base_url
                    .and_then(|base| url::Url::parse(base).ok())
                    .and_then(|u| u.host_str().map(str::to_string))
            };
            if let Some(host) = standalone_host {
                let mut spec = serde_json::json!({
                    "url": format!("https://{host}:{}/derp", listen.port()),
                    "ip_derp": true,
                });
                if self.config.stun_port > 0 {
                    spec["stun_port"] = serde_json::json!(self.config.stun_port);
                }
                if let Some(ref pin) = self.cert_sha256 {
                    spec["cert_sha256"] = serde_json::json!(pin);
                }
                return vec![spec];
            }
        }

        if let Some(base) = fallback_base_url.map(str::trim).filter(|s| !s.is_empty()) {
            let mut spec = serde_json::json!({
                "url": format!("{}/derp", base.trim_end_matches('/')),
                "ip_derp": false,
            });
            if self.config.stun_port > 0 {
                spec["stun_port"] = serde_json::json!(self.config.stun_port);
            }
            return vec![spec];
        }
        Vec::new()
    }

    pub fn advertised_server_spec(&self, fallback_base_url: Option<&str>) -> Option<serde_json::Value> {
        self.advertised_server_specs(fallback_base_url).into_iter().next()
    }

    fn try_acquire_conn(self: &Arc<Self>, ip: IpAddr) -> Option<ConnGuard> {
        let mut prev = self.total_conns.load(Ordering::Relaxed);
        loop {
            if prev >= self.config.max_conns {
                return None;
            }
            match self.total_conns.compare_exchange_weak(
                prev,
                prev + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(cur) => prev = cur,
            }
        }
        let mut per_ip = self.ip_counts.entry(ip).or_insert(0);
        if *per_ip >= self.config.max_conns_per_ip {
            drop(per_ip);
            self.total_conns.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        *per_ip += 1;
        drop(per_ip);
        Some(ConnGuard {
            hub: Arc::clone(self),
            ip,
        })
    }

    fn check_token(&self, candidate: Option<&str>) -> bool {
        let Some(expected) = self.config.token.as_deref() else {
            return false;
        };
        let Some(got) = candidate else {
            return false;
        };
        expected.as_bytes().ct_eq(got.as_bytes()).into()
    }

    fn check_account_node_entry(
        &self,
        client_pub: &[u8; 32],
    ) -> Option<(String, Option<String>, u64, Option<Instant>)> {
        let now = Instant::now();
        let entry = self.allowed_nodes.get(client_pub)?;
        if let Some(exp) = entry.expires_at {
            if exp <= now {
                drop(entry);
                // Re-check expiry atomically inside remove_if so a concurrent
                // renewal is never deleted by a stale expiry check.
                self.allowed_nodes
                    .remove_if(client_pub, |_, v| v.expires_at.is_some_and(|e| e <= now));
                return None;
            }
        }
        Some((
            entry.user_id.clone(),
            entry.device_id.clone(),
            entry.auth_version,
            entry.expires_at,
        ))
    }

    async fn verify_account_node(
        &self,
        client_pub: &[u8; 32],
        expected_user_id: Option<&str>,
    ) -> Option<(String, Option<String>, u64, Option<Instant>)> {
        let (uid, device_id, auth_ver, exp) = self.check_account_node_entry(client_pub)?;
        if expected_user_id.is_some_and(|expected| expected != uid) {
            return None;
        }
        if let Some(store) = self.store.get() {
            match store.get_user_access(&uid).await {
                Ok(user) if user.status == "active" && user.auth_version == auth_ver => {}
                Ok(_) | Err(omts_storage::StorageError::NotFound) => {
                    self.allowed_nodes.remove_if(client_pub, |_, v| {
                        v.user_id == uid && v.auth_version == auth_ver
                    });
                    return None;
                }
                Err(err) => {
                    tracing::warn!(user_id = %uid, %err, "DERP account verification DB lookup failed; failing closed");
                    return None;
                }
            }
            if let Some(ref did) = device_id {
                match store.get_device_by_id(&uid, did).await {
                    Ok(dev) if dev.status == "active" => {}
                    Ok(_) | Err(omts_storage::StorageError::NotFound) => {
                        self.allowed_nodes.remove_if(client_pub, |_, v| {
                            v.device_id.as_deref() == Some(did.as_str())
                        });
                        return None;
                    }
                    Err(err) => {
                        tracing::warn!(device_id = %did, %err, "DERP device verification DB lookup failed; failing closed");
                        return None;
                    }
                }
            }
        }
        Some((uid, device_id, auth_ver, exp))
    }

    /// Enforce punch-only packet rules when `config.no_relay == true`.
    /// Returns:
    /// - `Ok(true)` -> forward packet normally
    /// - `Ok(false)` -> drop packet silently (e.g. non-OMTD freeloading)
    /// - `Err(stream_id)` -> handshake relay budget exceeded; send OMTD CLOSE to both peers
    pub(crate) fn check_punch_only_packet(
        &self,
        src: [u8; 32],
        dst: [u8; 32],
        pkt: &[u8],
    ) -> Result<bool, u32> {
        if !self.config.no_relay {
            return Ok(true);
        }
        if pkt.len() < OMTD_HEADER_LEN || &pkt[0..4] != OMTD_MAGIC {
            return Ok(false);
        }
        let kind = pkt[4];
        let stream_id = u32::from_be_bytes([pkt[6], pkt[7], pkt[8], pkt[9]]);
        let pair_key = if src <= dst {
            (src, dst, stream_id)
        } else {
            (dst, src, stream_id)
        };
        let now = Instant::now();
        let mut table = self
            .punch_budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        table.sweep_expired(now, false);
        match kind {
            OMTD_KIND_OPEN => {
                if pkt.len() > PUNCH_ONLY_MAX_SIGNAL_PACKET_BYTES {
                    return Ok(false);
                }
                if let Some(state) = table.streams.get_mut(&pair_key) {
                    match state {
                        PunchStreamState::Exhausted { .. } => return Ok(false),
                        PunchStreamState::Handshaking {
                            started,
                            ctrl_packets,
                            opener,
                            ..
                        } => {
                            *ctrl_packets = ctrl_packets.saturating_add(1);
                            if *ctrl_packets > PUNCH_ONLY_MAX_CTRL_PACKETS
                                || now.duration_since(*started) > PUNCH_ONLY_MAX_HANDSHAKE_AGE
                            {
                                let op = *opener;
                                *state = PunchStreamState::Exhausted {
                                    at: now,
                                    opener: op,
                                };
                                return Err(stream_id);
                            }
                            return Ok(true);
                        }
                    }
                }
                if table.streams.len() >= PUNCH_ONLY_MAX_TRACKED_STREAMS {
                    // Already swept within PUNCH_ONLY_SWEEP_INTERVAL at entry; fail
                    // closed without bypassing the sweep throttle on every packet.
                    return Ok(false);
                }
                let src_used = table.src_counts.get(&src).copied().unwrap_or(0);
                if src_used >= PUNCH_ONLY_MAX_STREAMS_PER_SRC {
                    return Ok(false);
                }
                table.streams.insert(
                    pair_key,
                    PunchStreamState::Handshaking {
                        started: now,
                        data_bytes: 0,
                        ctrl_packets: 1,
                        opener: src,
                        switch_seen_from: None,
                    },
                );
                *table.src_counts.entry(src).or_insert(0) += 1;
                Ok(true)
            }
            OMTD_KIND_OPEN_ACK | OMTD_KIND_P2P_SIGNAL => {
                if pkt.len() > PUNCH_ONLY_MAX_SIGNAL_PACKET_BYTES {
                    return Ok(false);
                }
                let Some(state) = table.streams.get_mut(&pair_key) else {
                    return Ok(false);
                };
                match state {
                    PunchStreamState::Exhausted { .. } => Ok(false),
                    PunchStreamState::Handshaking {
                        started,
                        ctrl_packets,
                        opener,
                        ..
                    } => {
                        *ctrl_packets = ctrl_packets.saturating_add(1);
                        if *ctrl_packets > PUNCH_ONLY_MAX_CTRL_PACKETS
                            || now.duration_since(*started) > PUNCH_ONLY_MAX_HANDSHAKE_AGE
                        {
                            let op = *opener;
                            *state = PunchStreamState::Exhausted {
                                at: now,
                                opener: op,
                            };
                            return Err(stream_id);
                        }
                        Ok(true)
                    }
                }
            }
            OMTD_KIND_CLOSE => {
                if pkt.len() > PUNCH_ONLY_MAX_SIGNAL_PACKET_BYTES {
                    return Ok(false);
                }
                let Some(state) = table.streams.get_mut(&pair_key) else {
                    return Ok(false);
                };
                match state {
                    PunchStreamState::Exhausted { .. } => Ok(false),
                    PunchStreamState::Handshaking { opener, .. } => {
                        let op = *opener;
                        *state = PunchStreamState::Exhausted {
                            at: now,
                            opener: op,
                        };
                        Ok(true)
                    }
                }
            }
            OMTD_KIND_SWITCH_P2P => {
                if pkt.len() > PUNCH_ONLY_MAX_SIGNAL_PACKET_BYTES {
                    return Ok(false);
                }
                let Some(state) = table.streams.get_mut(&pair_key) else {
                    return Ok(false);
                };
                match state {
                    PunchStreamState::Exhausted { .. } => Ok(false),
                    PunchStreamState::Handshaking {
                        started,
                        ctrl_packets,
                        opener,
                        switch_seen_from,
                        ..
                    } => {
                        *ctrl_packets = ctrl_packets.saturating_add(1);
                        if *ctrl_packets > PUNCH_ONLY_MAX_CTRL_PACKETS
                            || now.duration_since(*started) > PUNCH_ONLY_MAX_HANDSHAKE_AGE
                        {
                            let op = *opener;
                            *state = PunchStreamState::Exhausted {
                                at: now,
                                opener: op,
                            };
                            return Err(stream_id);
                        }
                        match *switch_seen_from {
                            None => {
                                // First side sent SWITCH_P2P: forward it and wait for the
                                // peer's matching SWITCH_P2P before retiring the stream.
                                *switch_seen_from = Some(src);
                                Ok(true)
                            }
                            Some(first) if first != src => {
                                // Both peers have now exchanged SWITCH_P2P: forward this
                                // final confirmation and mark the stream terminal.
                                let op = *opener;
                                *state = PunchStreamState::Exhausted {
                                    at: now,
                                    opener: op,
                                };
                                Ok(true)
                            }
                            Some(_) => {
                                // Duplicate SWITCH_P2P from the same side: drop cleanly.
                                Ok(false)
                            }
                        }
                    }
                }
            }
            OMTD_KIND_DATA => {
                let Some(state) = table.streams.get_mut(&pair_key) else {
                    return Ok(false);
                };
                match state {
                    PunchStreamState::Exhausted { .. } => Ok(false),
                    PunchStreamState::Handshaking {
                        started,
                        data_bytes,
                        opener,
                        switch_seen_from,
                        ..
                    } => {
                        // Drop DATA only from the side that has already sent SWITCH_P2P;
                        // the peer may still have legitimate in-flight handshake DATA
                        // before its own SWITCH_P2P (still bounded by age + 48 KiB budget).
                        if *switch_seen_from == Some(src) {
                            return Ok(false);
                        }
                        if now.duration_since(*started) > PUNCH_ONLY_MAX_HANDSHAKE_AGE {
                            let op = *opener;
                            *state = PunchStreamState::Exhausted {
                                at: now,
                                opener: op,
                            };
                            return Err(stream_id);
                        }
                        let next_bytes = data_bytes.saturating_add(pkt.len());
                        if next_bytes > PUNCH_ONLY_MAX_HANDSHAKE_BYTES {
                            let op = *opener;
                            *state = PunchStreamState::Exhausted {
                                at: now,
                                opener: op,
                            };
                            return Err(stream_id);
                        }
                        *data_bytes = next_bytes;
                        Ok(true)
                    }
                }
            }
            _ => Ok(false),
        }
    }

    /// Spawn the standalone IP-DERP TLS listener if `--derp-listen` is configured.
    pub async fn spawn_standalone_listener(self: Arc<Self>) -> Result<(), String> {
        let Some(addr) = self.config.listen else {
            return Ok(());
        };
        let Some(acceptor) = self.tls_acceptor.clone() else {
            return Err("DERP standalone listener requested without TLS acceptor".into());
        };
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| format!("bind IP-DERP listener {addr}: {e}"))?;
        tracing::info!(
            listen = %addr,
            policy = self.config.policy.as_str(),
            cert_sha256 = self.cert_sha256.as_deref().unwrap_or(""),
            "omts IP-DERP TLS server listening"
        );
        tokio::spawn(async move {
            loop {
                let (tcp, peer_addr) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::debug!(%err, "IP-DERP accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let _ = tcp.set_nodelay(true);
                let hub = Arc::clone(&self);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Some(guard) = hub.try_acquire_conn(peer_addr.ip()) else {
                        return;
                    };
                    let Ok(Ok(tls)) =
                        tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await
                    else {
                        return;
                    };
                    if let Err(err) = handle_raw_http_derp(&hub, tls, peer_addr.ip(), guard).await {
                        tracing::debug!(%err, remote = %peer_addr, "IP-DERP connection ended");
                    }
                });
            }
        });
        Ok(())
    }
}

struct ConnGuard {
    hub: Arc<DerpHub>,
    ip: IpAddr,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.hub.total_conns.fetch_sub(1, Ordering::AcqRel);
        if let dashmap::mapref::entry::Entry::Occupied(mut entry) = self.hub.ip_counts.entry(self.ip) {
            if *entry.get() <= 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
    }
}

/// Handle a raw HTTP/1.1 connection on the standalone IP-DERP TLS listener.
async fn handle_raw_http_derp<S>(
    hub: &Arc<DerpHub>,
    mut stream: S,
    remote_ip: IpAddr,
    guard: ConnGuard,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    while buf.len() < 8192 {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err("HTTP header read timeout".into());
        }
        let n = tokio::time::timeout(rem, stream.read(&mut byte))
            .await
            .map_err(|_| "HTTP header read timeout".to_string())?
            .map_err(|e| format!("HTTP read: {e}"))?;
        if n == 0 {
            return Err("EOF before HTTP headers".into());
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = std::str::from_utf8(&buf).map_err(|_| "non-UTF8 HTTP headers".to_string())?;
    let mut lines = header_text.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    let path = raw_target.split('?').next().unwrap_or("");

    let mut upgrade_derp = false;
    let mut header_token: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if kl == "upgrade" && val.eq_ignore_ascii_case("derp") {
                upgrade_derp = true;
            } else if kl == "x-omt-derp-token" && !val.is_empty() {
                header_token = Some(val.to_string());
            } else if kl == "authorization" && header_token.is_none() {
                if let Some(rest) = val.strip_prefix("Bearer ").or_else(|| val.strip_prefix("bearer ")) {
                    if !rest.trim().is_empty() {
                        header_token = Some(rest.trim().to_string());
                    }
                }
            }
        }
    }

    if path == "/generate_204" {
        let _ = stream
            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }
    if path == "/derp/probe" || path == "/derp/latency-check" {
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
        return Ok(());
    }
    if method != "GET" || !path.ends_with("/derp") || !upgrade_derp {
        let _ = stream
            .write_all(b"HTTP/1.1 426 Upgrade Required\r\nUpgrade: DERP\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }

    stream
        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: DERP\r\nConnection: Upgrade\r\n\r\n")
        .await
        .map_err(|e| format!("write 101: {e}"))?;
    stream.flush().await.map_err(|e| format!("flush 101: {e}"))?;

    serve_derp_session(Arc::clone(hub), stream, remote_ip, header_token, guard).await
}

pub async fn handle_derp_upgrade_for_hub(
    hub: Arc<DerpHub>,
    trust_proxy: bool,
    req: Request,
) -> Response {
    if !hub.is_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let upgrade_hdr = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !upgrade_hdr.eq_ignore_ascii_case("derp") {
        return (
            StatusCode::UPGRADE_REQUIRED,
            [(header::UPGRADE, HeaderValue::from_static("DERP"))],
            "DERP upgrade required",
        )
            .into_response();
    }

    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0)
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
    let remote_ip = crate::net::proxy_aware_ip_addr(req.headers(), &peer_addr, trust_proxy);

    let Some(guard) = hub.try_acquire_conn(remote_ip) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };

    let header_token = req
        .headers()
        .get("x-omt-derp-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    tokio::spawn(async move {
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => {
                let io = hyper_util::rt::TokioIo::new(upgraded);
                if let Err(err) =
                    serve_derp_session(hub, io, remote_ip, header_token, guard).await
                {
                    tracing::debug!(%err, %remote_ip, "HTTP /derp session ended");
                }
            }
            Err(err) => {
                tracing::debug!(%err, %remote_ip, "HTTP /derp upgrade failed");
                drop(guard);
            }
        }
    });

    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::UPGRADE, "DERP")
        .header(header::CONNECTION, "Upgrade")
        .body(Body::empty())
        .unwrap()
}

pub fn handle_derp_probe_for_hub(hub: &DerpHub) -> Response {
    if !hub.is_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(serde_json::json!({
        "status": "ok",
        "mode": if hub.config.no_relay { "punch_only" } else { "relay" },
        "relay": !hub.config.no_relay,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct DerpClientInfoJson {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    token: Option<String>,
}

async fn serve_derp_session<S>(
    hub: Arc<DerpHub>,
    mut stream: S,
    _remote_ip: IpAddr,
    header_token: Option<String>,
    _guard: ConnGuard,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // 1. Send FrameServerKey: 8B DERP_MAGIC + 32B server Curve25519 pubkey
    let mut server_key_payload = Vec::with_capacity(40);
    server_key_payload.extend_from_slice(DERP_MAGIC);
    server_key_payload.extend_from_slice(hub.server_public.as_bytes());
    tokio::time::timeout(
        WRITE_TIMEOUT,
        write_frame(&mut stream, FRAME_SERVER_KEY, &server_key_payload),
    )
    .await
    .map_err(|_| "DERP write server key timeout".to_string())??;
    stream.flush().await.map_err(|e| format!("flush server key: {e}"))?;

    // 2. Read FrameClientInfo: 32B client_pub + 24B nonce + NaCl box(JSON)
    let (ft, payload) = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame(&mut stream))
        .await
        .map_err(|_| "DERP client info timeout".to_string())??;
    if ft != FRAME_CLIENT_INFO || payload.len() < 32 + 24 + 16 {
        return Err(format!("unexpected initial DERP frame type=0x{ft:02x} len={}", payload.len()));
    }
    let mut client_pub = [0u8; 32];
    client_pub.copy_from_slice(&payload[..32]);
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&payload[32..56]);
    let boxed = &payload[56..];
    let plain = nacl_box_open(&hub.server_secret.to_bytes(), &client_pub, &nonce, boxed)
        .map_err(|e| format!("DERP client info decrypt failed: {e}"))?;
    let client_info: DerpClientInfoJson = serde_json::from_slice(&plain)
        .map_err(|e| format!("DERP client info JSON invalid: {e}"))?;
    let _ = client_info.version;

    // 3. Enforce access policy BEFORE acknowledging with FrameServerInfo
    let (owner_user_id, owner_device_id) = match hub.config.policy {
        DerpAccessPolicy::Public => (None, None),
        DerpAccessPolicy::Token => {
            let candidate = header_token.as_deref().or(client_info.token.as_deref());
            if !hub.check_token(candidate) {
                return Err("DERP access denied: invalid token".into());
            }
            (None, None)
        }
        DerpAccessPolicy::Account => {
            let Some((uid, did, _, _)) = hub.verify_account_node(&client_pub, None).await else {
                return Err("DERP access denied: node key not registered to any active account".into());
            };
            (Some(uid), did)
        }
    };

    // 4. Send FrameServerInfo: 24B nonce + NaCl box({"version":2})
    let mut srv_nonce = [0u8; 24];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut srv_nonce);
    let srv_info_json = br#"{"version":2}"#;
    let srv_box = nacl_box_seal(&hub.server_secret.to_bytes(), &client_pub, &srv_nonce, srv_info_json)?;
    let mut srv_info_payload = Vec::with_capacity(24 + srv_box.len());
    srv_info_payload.extend_from_slice(&srv_nonce);
    srv_info_payload.extend_from_slice(&srv_box);
    tokio::time::timeout(
        WRITE_TIMEOUT,
        write_frame(&mut stream, FRAME_SERVER_INFO, &srv_info_payload),
    )
    .await
    .map_err(|_| "DERP write server info timeout".to_string())??;
    stream.flush().await.map_err(|e| format!("flush server info: {e}"))?;

    // 5. Register peer in routing table; immediately cancel any superseded connection
    let conn_id = hub.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel::<Vec<u8>>(PEER_OUTBOUND_QUEUE);
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let self_tx = tx.clone();
    if let Some(old) = hub.peers.insert(
        client_pub,
        PeerHandle {
            conn_id,
            tx,
            owner_user_id: owner_user_id.clone(),
            owner_device_id,
            cancel_tx,
        },
    ) {
        let _ = old.cancel_tx.send(true);
    }

    let result = run_derp_loop(
        &hub,
        stream,
        client_pub,
        conn_id,
        owner_user_id.as_deref(),
        self_tx,
        rx,
        cancel_rx,
    )
    .await;

    // 6. Atomically remove only if this connection is still the active entry for `client_pub`
    hub.peers.remove_if(&client_pub, |_, cur| cur.conn_id == conn_id);
    result
}

/// Split reader and writer halves so `read_frame` is NEVER cancelled mid-frame
/// by outbound traffic or keepalives, and DashMap guards are NEVER held across `.await`.
#[allow(clippy::too_many_arguments)]
async fn run_derp_loop<S>(
    hub: &Arc<DerpHub>,
    stream: S,
    client_pub: [u8; 32],
    conn_id: u64,
    owner_user_id: Option<&str>,
    self_tx: mpsc::Sender<Vec<u8>>,
    mut rx: mpsc::Receiver<Vec<u8>>,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (mut reader, mut writer) = tokio::io::split(stream);

    let read_fut = async {
        loop {
            let (ft, payload) = tokio::time::timeout(IDLE_READ_TIMEOUT, read_frame(&mut reader))
                .await
                .map_err(|_| "DERP peer idle timeout".to_string())??;
            // Ensure this connection is still the active peer for `client_pub`.
            let is_current = hub
                .peers
                .get(&client_pub)
                .is_some_and(|p| p.conn_id == conn_id);
            if !is_current {
                return Err("DERP connection superseded".into());
            }
            // Re-validate node registration TTL / revocation under Account policy.
            if hub.config.policy == DerpAccessPolicy::Account
                && hub
                    .check_account_node_entry(&client_pub)
                    .map(|(u, _, _, _)| u)
                    .as_deref()
                    != owner_user_id
            {
                return Err("DERP node authorization expired or revoked".into());
            }
            match ft {
                FRAME_SEND_PACKET => {
                    if payload.len() < 32 || payload.len() - 32 > MAX_PACKET_PAYLOAD {
                        continue;
                    }
                    let mut dst = [0u8; 32];
                    dst.copy_from_slice(&payload[..32]);
                    let pkt = &payload[32..];
                    // Clone sender and drop DashMap guard BEFORE any async or channel send.
                    let peer_target = hub.peers.get(&dst).map(|p| {
                        (
                            p.conn_id,
                            p.tx.clone(),
                            p.owner_user_id.clone(),
                            p.cancel_tx.clone(),
                        )
                    });
                    if let Some((target_cid, peer_tx, peer_owner, target_cancel)) = peer_target {
                        if hub.config.policy == DerpAccessPolicy::Account {
                            if peer_owner.as_deref() != owner_user_id {
                                let _ = self_tx.try_send(encode_frame(FRAME_PEER_GONE, &dst));
                                continue;
                            }
                            let target_valid = hub
                                .check_account_node_entry(&dst)
                                .map(|(u, _, _, _)| u)
                                .as_deref()
                                == owner_user_id;
                            if !target_valid {
                                hub.peers.remove_if(&dst, |_, cur| cur.conn_id == target_cid);
                                let _ = target_cancel.send(true);
                                let _ = self_tx.try_send(encode_frame(FRAME_PEER_GONE, &dst));
                                continue;
                            }
                        }
                        match hub.check_forward(client_pub, dst, pkt).await {
                            Ok(true) => {
                                let mut recv_payload = Vec::with_capacity(32 + pkt.len());
                                recv_payload.extend_from_slice(&client_pub);
                                recv_payload.extend_from_slice(pkt);
                                let _ = peer_tx.try_send(encode_frame(FRAME_RECV_PACKET, &recv_payload));
                            }
                            Ok(false) => {
                                // Drop non-OMTD or oversized packet on punch-only server.
                            }
                            Err(stream_id) => {
                                // Handshake budget exhausted without P2P cutover: notify both peers
                                // cleanly with OMTD_KIND_CLOSE so clients do not hang waiting for relay.
                                let mut close_pkt = Vec::with_capacity(OMTD_HEADER_LEN + PUNCH_ONLY_CLOSE_REASON.len());
                                close_pkt.extend_from_slice(OMTD_MAGIC);
                                close_pkt.push(OMTD_KIND_CLOSE);
                                close_pkt.push(0);
                                close_pkt.extend_from_slice(&stream_id.to_be_bytes());
                                close_pkt.extend_from_slice(&0u32.to_be_bytes());
                                close_pkt.extend_from_slice(&0u16.to_be_bytes());
                                close_pkt.extend_from_slice(PUNCH_ONLY_CLOSE_REASON);
                                let mut to_dst = Vec::with_capacity(32 + close_pkt.len());
                                to_dst.extend_from_slice(&client_pub);
                                to_dst.extend_from_slice(&close_pkt);
                                let _ = peer_tx.try_send(encode_frame(FRAME_RECV_PACKET, &to_dst));
                                let mut to_src = Vec::with_capacity(32 + close_pkt.len());
                                to_src.extend_from_slice(&dst);
                                to_src.extend_from_slice(&close_pkt);
                                let _ = self_tx.try_send(encode_frame(FRAME_RECV_PACKET, &to_src));
                            }
                        }
                    } else {
                        let _ = self_tx.try_send(encode_frame(FRAME_PEER_GONE, &dst));
                    }
                }
                FRAME_PING => {
                    if payload.len() == 8 {
                        let _ = self_tx.try_send(encode_frame(FRAME_PONG, &payload));
                    }
                }
                FRAME_KEEP_ALIVE | FRAME_NOTE_PREFERRED | FRAME_PONG => {}
                _ => {}
            }
        }
    };

    let write_fut = async {
        let mut ka_tick = tokio::time::interval(KEEPALIVE_INTERVAL);
        ka_tick.reset();
        loop {
            tokio::select! {
                biased;
                maybe_out = rx.recv() => {
                    match maybe_out {
                        Some(raw_frame) => {
                            tokio::time::timeout(WRITE_TIMEOUT, async {
                                writer.write_all(&raw_frame).await?;
                                writer.flush().await
                            })
                            .await
                            .map_err(|_| "DERP write timeout".to_string())?
                            .map_err(|e| format!("write peer frame: {e}"))?;
                        }
                        None => return Ok(()),
                    }
                }
                _ = ka_tick.tick() => {
                    let ka = encode_frame(FRAME_KEEP_ALIVE, &[]);
                    tokio::time::timeout(WRITE_TIMEOUT, async {
                        writer.write_all(&ka).await?;
                        writer.flush().await
                    })
                    .await
                    .map_err(|_| "DERP keepalive write timeout".to_string())?
                    .map_err(|e| format!("write keepalive: {e}"))?;
                }
            }
        }
    };

    // Independent authorization & expiry watchdog: wakes up on node TTL expiry
    // or every 30s to re-verify DB account status/auth_version even under
    // continuous outbound traffic.
    let auth_watch_fut = async {
        if hub.config.policy != DerpAccessPolicy::Account {
            std::future::pending::<()>().await;
            return Ok(());
        }
        loop {
            let next_wait = match hub.check_account_node_entry(&client_pub) {
                Some((uid, _, _, exp)) if Some(uid.as_str()) == owner_user_id => {
                    let until_exp = exp
                        .map(|e| e.saturating_duration_since(Instant::now()))
                        .unwrap_or(ACCOUNT_RECHECK_INTERVAL);
                    until_exp.min(ACCOUNT_RECHECK_INTERVAL)
                }
                _ => return Err("DERP node authorization expired or revoked".into()),
            };
            tokio::time::sleep(next_wait.max(Duration::from_millis(25))).await;
            if hub.verify_account_node(&client_pub, owner_user_id).await.is_none() {
                return Err("DERP node authorization expired or revoked".into());
            }
        }
    };

    let cancel_fut = async {
        if *cancel_rx.borrow() {
            return Err("DERP connection superseded or revoked".to_string());
        }
        while cancel_rx.changed().await.is_ok() {
            if *cancel_rx.borrow() {
                return Err("DERP connection superseded or revoked".to_string());
            }
        }
        Err("DERP connection cancelled".to_string())
    };

    tokio::select! {
        res = cancel_fut => res,
        res = auth_watch_fut => res,
        res = read_fut => res,
        res = write_fut => res,
    }
}

fn encode_frame(frame_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(frame_type);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

async fn write_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    frame_type: u8,
    payload: &[u8],
) -> Result<(), String> {
    let buf = encode_frame(frame_type, payload);
    w.write_all(&buf).await.map_err(|e| format!("DERP write frame: {e}"))
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<(u8, Vec<u8>), String> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)
        .await
        .map_err(|e| format!("DERP read header: {e}"))?;
    let frame_type = hdr[0];
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_DERP_FRAME_LEN {
        return Err(format!("DERP frame too large: {len} > {MAX_DERP_FRAME_LEN}"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)
            .await
            .map_err(|e| format!("DERP read payload: {e}"))?;
    }
    Ok((frame_type, payload))
}

// =========================================================================
// Pure-Rust NaCl crypto_box (X25519 + HSalsa20 + XSalsa20-Poly1305)
// Wire-identical to crates/omt-p2p/src/derp.rs and Tailscale derper.
// =========================================================================

fn salsa20_core(input: &[u32; 16]) -> [u32; 16] {
    let mut x = *input;
    for _ in 0..10 {
        x[4] ^= x[0].wrapping_add(x[12]).rotate_left(7);
        x[8] ^= x[4].wrapping_add(x[0]).rotate_left(9);
        x[12] ^= x[8].wrapping_add(x[4]).rotate_left(13);
        x[0] ^= x[12].wrapping_add(x[8]).rotate_left(18);
        x[9] ^= x[5].wrapping_add(x[1]).rotate_left(7);
        x[13] ^= x[9].wrapping_add(x[5]).rotate_left(9);
        x[1] ^= x[13].wrapping_add(x[9]).rotate_left(13);
        x[5] ^= x[1].wrapping_add(x[13]).rotate_left(18);
        x[14] ^= x[10].wrapping_add(x[6]).rotate_left(7);
        x[2] ^= x[14].wrapping_add(x[10]).rotate_left(9);
        x[6] ^= x[2].wrapping_add(x[14]).rotate_left(13);
        x[10] ^= x[6].wrapping_add(x[2]).rotate_left(18);
        x[3] ^= x[15].wrapping_add(x[11]).rotate_left(7);
        x[7] ^= x[3].wrapping_add(x[15]).rotate_left(9);
        x[11] ^= x[7].wrapping_add(x[3]).rotate_left(13);
        x[15] ^= x[11].wrapping_add(x[7]).rotate_left(18);

        x[1] ^= x[0].wrapping_add(x[3]).rotate_left(7);
        x[2] ^= x[1].wrapping_add(x[0]).rotate_left(9);
        x[3] ^= x[2].wrapping_add(x[1]).rotate_left(13);
        x[0] ^= x[3].wrapping_add(x[2]).rotate_left(18);
        x[6] ^= x[5].wrapping_add(x[4]).rotate_left(7);
        x[7] ^= x[6].wrapping_add(x[5]).rotate_left(9);
        x[4] ^= x[7].wrapping_add(x[6]).rotate_left(13);
        x[5] ^= x[4].wrapping_add(x[7]).rotate_left(18);
        x[11] ^= x[10].wrapping_add(x[9]).rotate_left(7);
        x[8] ^= x[11].wrapping_add(x[10]).rotate_left(9);
        x[9] ^= x[8].wrapping_add(x[11]).rotate_left(13);
        x[10] ^= x[9].wrapping_add(x[8]).rotate_left(18);
        x[12] ^= x[15].wrapping_add(x[14]).rotate_left(7);
        x[13] ^= x[12].wrapping_add(x[15]).rotate_left(9);
        x[14] ^= x[13].wrapping_add(x[12]).rotate_left(13);
        x[15] ^= x[14].wrapping_add(x[13]).rotate_left(18);
    }
    x
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn hsalsa20(key: &[u8; 32], nonce16: &[u8; 16]) -> [u8; 32] {
    let state = [
        0x6170_7865,
        le32(&key[0..4]),
        le32(&key[4..8]),
        le32(&key[8..12]),
        le32(&key[12..16]),
        0x3320_646e,
        le32(&nonce16[0..4]),
        le32(&nonce16[4..8]),
        le32(&nonce16[8..12]),
        le32(&nonce16[12..16]),
        0x7962_2d32,
        le32(&key[16..20]),
        le32(&key[20..24]),
        le32(&key[24..28]),
        le32(&key[28..32]),
        0x6b20_6574,
    ];
    let x = salsa20_core(&state);
    let mut out = [0u8; 32];
    for (i, word) in [x[0], x[5], x[10], x[15], x[6], x[7], x[8], x[9]]
        .iter()
        .enumerate()
    {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn salsa20_block(key: &[u8; 32], nonce8: &[u8; 8], counter: u64) -> [u8; 64] {
    let state = [
        0x6170_7865,
        le32(&key[0..4]),
        le32(&key[4..8]),
        le32(&key[8..12]),
        le32(&key[12..16]),
        0x3320_646e,
        le32(&nonce8[0..4]),
        le32(&nonce8[4..8]),
        (counter & 0xffff_ffff) as u32,
        (counter >> 32) as u32,
        0x7962_2d32,
        le32(&key[16..20]),
        le32(&key[20..24]),
        le32(&key[24..28]),
        le32(&key[28..32]),
        0x6b20_6574,
    ];
    let x = salsa20_core(&state);
    let mut out = [0u8; 64];
    for i in 0..16 {
        let w = x[i].wrapping_add(state[i]);
        out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn nacl_box_shared_key(our_secret: &[u8; 32], peer_public: &[u8; 32]) -> Result<[u8; 32], String> {
    let secret = StaticSecret::from(*our_secret);
    let peer = PublicKey::from(*peer_public);
    let shared = secret.diffie_hellman(&peer);
    if !shared.was_contributory() {
        return Err("low-order X25519 peer public key rejected".into());
    }
    Ok(hsalsa20(shared.as_bytes(), &[0u8; 16]))
}

pub(crate) fn nacl_box_seal(
    our_secret: &[u8; 32],
    peer_public: &[u8; 32],
    nonce: &[u8; 24],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    let shared = nacl_box_shared_key(our_secret, peer_public)?;
    let n16: [u8; 16] = nonce[0..16].try_into().unwrap();
    let n8: [u8; 8] = nonce[16..24].try_into().unwrap();
    let subkey = hsalsa20(&shared, &n16);
    let block0 = salsa20_block(&subkey, &n8, 0);
    let poly_key: [u8; 32] = block0[0..32].try_into().unwrap();

    let mut ciphertext = Vec::with_capacity(plaintext.len());
    let first_take = plaintext.len().min(32);
    for i in 0..first_take {
        ciphertext.push(plaintext[i] ^ block0[32 + i]);
    }
    let mut offset = first_take;
    let mut counter = 1u64;
    while offset < plaintext.len() {
        let block = salsa20_block(&subkey, &n8, counter);
        let take = (plaintext.len() - offset).min(64);
        for i in 0..take {
            ciphertext.push(plaintext[offset + i] ^ block[i]);
        }
        offset += take;
        counter += 1;
    }

    let poly = Poly1305::new((&poly_key).into());
    let tag = poly.compute_unpadded(&ciphertext);
    let mut out = Vec::with_capacity(16 + ciphertext.len());
    out.extend_from_slice(tag.as_slice());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub(crate) fn nacl_box_open(
    our_secret: &[u8; 32],
    peer_public: &[u8; 32],
    nonce: &[u8; 24],
    ciphertext_with_tag: &[u8],
) -> Result<Vec<u8>, String> {
    if ciphertext_with_tag.len() < 16 {
        return Err("ciphertext shorter than Poly1305 tag".into());
    }
    let shared = nacl_box_shared_key(our_secret, peer_public)?;
    let n16: [u8; 16] = nonce[0..16].try_into().unwrap();
    let n8: [u8; 8] = nonce[16..24].try_into().unwrap();
    let subkey = hsalsa20(&shared, &n16);
    let block0 = salsa20_block(&subkey, &n8, 0);
    let poly_key: [u8; 32] = block0[0..32].try_into().unwrap();

    let tag = &ciphertext_with_tag[..16];
    let ciphertext = &ciphertext_with_tag[16..];
    let poly = Poly1305::new((&poly_key).into());
    let expected = poly.compute_unpadded(ciphertext);
    if !bool::from(expected.as_slice().ct_eq(tag)) {
        return Err("Poly1305 MAC mismatch".into());
    }

    let mut plaintext = Vec::with_capacity(ciphertext.len());
    let first_take = ciphertext.len().min(32);
    for i in 0..first_take {
        plaintext.push(ciphertext[i] ^ block0[32 + i]);
    }
    let mut offset = first_take;
    let mut counter = 1u64;
    while offset < ciphertext.len() {
        let block = salsa20_block(&subkey, &n8, counter);
        let take = (ciphertext.len() - offset).min(64);
        for i in 0..take {
            plaintext.push(ciphertext[offset + i] ^ block[i]);
        }
        offset += take;
        counter += 1;
    }
    Ok(plaintext)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    async fn client_handshake(
        stream: &mut tokio::io::DuplexStream,
        secret: &[u8; 32],
        pub_key: &[u8; 32],
        token: Option<&str>,
    ) -> Result<[u8; 32], String> {
        let (ft, payload) = read_frame(stream).await?;
        assert_eq!(ft, FRAME_SERVER_KEY);
        assert_eq!(&payload[..8], DERP_MAGIC);
        let mut srv_pub = [0u8; 32];
        srv_pub.copy_from_slice(&payload[8..40]);

        let info = match token {
            Some(t) => serde_json::json!({"version": 2, "token": t}),
            None => serde_json::json!({"version": 2}),
        };
        let nonce = [7u8; 24];
        let boxed = nacl_box_seal(secret, &srv_pub, &nonce, info.to_string().as_bytes())?;
        let mut ci = Vec::with_capacity(32 + 24 + boxed.len());
        ci.extend_from_slice(pub_key);
        ci.extend_from_slice(&nonce);
        ci.extend_from_slice(&boxed);
        write_frame(stream, FRAME_CLIENT_INFO, &ci).await?;
        stream.flush().await.unwrap();

        let (ft2, p2) = read_frame(stream).await?;
        if ft2 != FRAME_SERVER_INFO {
            return Err(format!("expected server info, got 0x{ft2:02x}"));
        }
        let n2: [u8; 24] = p2[..24].try_into().unwrap();
        let plain = nacl_box_open(secret, &srv_pub, &n2, &p2[24..])?;
        assert!(std::str::from_utf8(&plain).unwrap().contains("\"version\":2"));
        Ok(srv_pub)
    }

    #[tokio::test]
    async fn account_policy_isolates_users_and_relays_same_account_packets() {
        let hub = DerpHub::new(DerpServerConfig {
            enabled: true,
            policy: DerpAccessPolicy::Account,
            ..Default::default()
        })
        .unwrap();

        let s_a = StaticSecret::from([1u8; 32]);
        let p_a = *PublicKey::from(&s_a).as_bytes();
        let s_b = StaticSecret::from([2u8; 32]);
        let p_b = *PublicKey::from(&s_b).as_bytes();
        let s_c = StaticSecret::from([3u8; 32]);
        let p_c = *PublicKey::from(&s_c).as_bytes();
        let s_unreg = StaticSecret::from([4u8; 32]);
        let p_unreg = *PublicKey::from(&s_unreg).as_bytes();

        hub.register_node("user-1", 1, None, p_a, Some(Duration::from_secs(60))).unwrap();
        hub.register_node("user-1", 1, None, p_b, Some(Duration::from_secs(60))).unwrap();
        hub.register_node("user-2", 1, None, p_c, Some(Duration::from_secs(60))).unwrap();

        // Unregistered node must be rejected.
        let (mut c_bad, mut s_bad) = duplex(4096);
        let hub_bad = Arc::clone(&hub);
        let guard_bad = hub.try_acquire_conn(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)).unwrap();
        let srv_bad = tokio::spawn(async move {
            serve_derp_session(hub_bad, &mut s_bad, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), None, guard_bad).await
        });
        assert!(client_handshake(&mut c_bad, &s_unreg.to_bytes(), &p_unreg, None).await.is_err());
        assert!(srv_bad.await.unwrap().is_err());

        // Spawn A (user-1), B (user-1), C (user-2).
        let spawn_peer = |hub: Arc<DerpHub>| {
            let (client, mut server) = duplex(8192);
            let guard = hub.try_acquire_conn(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)).unwrap();
            let task = tokio::spawn(async move {
                let _ = serve_derp_session(hub, &mut server, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), None, guard).await;
            });
            (client, task)
        };
        let (mut c_a, t_a) = spawn_peer(Arc::clone(&hub));
        let (mut c_b, t_b) = spawn_peer(Arc::clone(&hub));
        let (mut c_c, t_c) = spawn_peer(Arc::clone(&hub));

        client_handshake(&mut c_a, &s_a.to_bytes(), &p_a, None).await.unwrap();
        client_handshake(&mut c_b, &s_b.to_bytes(), &p_b, None).await.unwrap();
        client_handshake(&mut c_c, &s_c.to_bytes(), &p_c, None).await.unwrap();

        // Same-account A -> B succeeds.
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&p_b);
        pkt.extend_from_slice(b"hello-same-user");
        write_frame(&mut c_a, FRAME_SEND_PACKET, &pkt).await.unwrap();
        c_a.flush().await.unwrap();
        let (ft, got) = read_frame(&mut c_b).await.unwrap();
        assert_eq!(ft, FRAME_RECV_PACKET);
        assert_eq!(&got[..32], &p_a);
        assert_eq!(&got[32..], b"hello-same-user");

        // Cross-account A (user-1) -> C (user-2) is blocked and yields FramePeerGone.
        let mut cross = Vec::new();
        cross.extend_from_slice(&p_c);
        cross.extend_from_slice(b"cross-account-blocked");
        write_frame(&mut c_a, FRAME_SEND_PACKET, &cross).await.unwrap();
        c_a.flush().await.unwrap();
        let (ft_gone, gone_pub) = read_frame(&mut c_a).await.unwrap();
        assert_eq!(ft_gone, FRAME_PEER_GONE);
        assert_eq!(gone_pub.as_slice(), &p_c);

        drop(c_a);
        drop(c_b);
        drop(c_c);
        let _ = tokio::join!(t_a, t_b, t_c);
    }

    #[tokio::test]
    async fn token_policy_enforces_shared_secret() {
        let hub = DerpHub::new(DerpServerConfig {
            enabled: true,
            policy: DerpAccessPolicy::Token,
            token: Some("s3cr3t-derp-tok".into()),
            ..Default::default()
        })
        .unwrap();
        let s = StaticSecret::from([9u8; 32]);
        let p = *PublicKey::from(&s).as_bytes();

        let (mut c_wrong, mut s_wrong) = duplex(4096);
        let h1 = Arc::clone(&hub);
        let g1 = hub.try_acquire_conn(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)).unwrap();
        let t1 = tokio::spawn(async move {
            serve_derp_session(h1, &mut s_wrong, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), None, g1).await
        });
        assert!(client_handshake(&mut c_wrong, &s.to_bytes(), &p, Some("wrong")).await.is_err());
        assert!(t1.await.unwrap().is_err());

        let (mut c_ok, mut s_ok) = duplex(4096);
        let h2 = Arc::clone(&hub);
        let g2 = hub.try_acquire_conn(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)).unwrap();
        let t2 = tokio::spawn(async move {
            let _ = serve_derp_session(h2, &mut s_ok, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), None, g2).await;
        });
        client_handshake(&mut c_ok, &s.to_bytes(), &p, Some("s3cr3t-derp-tok")).await.unwrap();
        // Verify Ping -> Pong works.
        write_frame(&mut c_ok, FRAME_PING, b"12345678").await.unwrap();
        c_ok.flush().await.unwrap();
        let (ft, pong) = read_frame(&mut c_ok).await.unwrap();
        assert_eq!(ft, FRAME_PONG);
        assert_eq!(pong.as_slice(), b"12345678");
        drop(c_ok);
        let _ = t2.await;
    }

    #[tokio::test]
    async fn public_policy_and_standalone_ip_derp_cert_generation() {
        let hub = DerpHub::new(DerpServerConfig {
            enabled: true,
            policy: DerpAccessPolicy::Public,
            listen: Some("127.0.0.1:0".parse().unwrap()),
            ip_derp: true,
            stun_port: 3478,
            ..Default::default()
        })
        .unwrap();
        assert!(hub.cert_sha256.as_ref().is_some_and(|h| h.len() == 64));
        // Standalone listener mode advertises a single IP-DERP endpoint with cert_sha256
        // so omtc never dials two endpoints backed by the same DerpHub.
        let specs = hub.advertised_server_specs(Some("https://example.com/omt"));
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0]["ip_derp"], true);
        assert_eq!(specs[0]["stun_port"], 3478);
        assert_eq!(specs[0]["cert_sha256"].as_str().unwrap().len(), 64);

        // Main-router mode (no standalone listen) advertises CA HTTPS /derp without pin.
        let main_hub = DerpHub::new(DerpServerConfig {
            enabled: true,
            policy: DerpAccessPolicy::Public,
            ..Default::default()
        })
        .unwrap();
        let main_specs = main_hub.advertised_server_specs(Some("https://example.com/omt"));
        assert_eq!(main_specs.len(), 1);
        assert_eq!(main_specs[0]["url"], "https://example.com/omt/derp");
        assert_eq!(main_specs[0]["ip_derp"], false);
        assert!(main_specs[0].get("cert_sha256").is_none());
    }

    #[test]
    fn punch_only_derp_allows_signaling_and_small_handshake_but_blocks_sustained_relay() {
        let hub = DerpHub::new(DerpServerConfig {
            enabled: true,
            policy: DerpAccessPolicy::Public,
            no_relay: true,
            ..Default::default()
        })
        .unwrap();
        let a = [1u8; 32];
        let b = [2u8; 32];
        // Non-OMTD third-party WireGuard packet must be dropped.
        assert_eq!(hub.check_punch_only_packet(a, b, b"random-wireguard-payload"), Ok(false));
        let mk_omtd = |kind: u8, sid: u32, payload_len: usize| {
            let mut pkt = Vec::with_capacity(OMTD_HEADER_LEN + payload_len);
            pkt.extend_from_slice(OMTD_MAGIC);
            pkt.push(kind);
            pkt.push(0);
            pkt.extend_from_slice(&sid.to_be_bytes());
            pkt.extend_from_slice(&0u32.to_be_bytes());
            pkt.extend_from_slice(&0u16.to_be_bytes());
            pkt.resize(OMTD_HEADER_LEN + payload_len, 0xAB);
            pkt
        };
        // Unsolicited DATA or P2P_SIGNAL for unknown stream must be dropped.
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_DATA, 99, 64)), Ok(false));
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_P2P_SIGNAL, 99, 64)), Ok(false));
        // Signaling frames after OPEN pass.
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_OPEN, 7, 4)), Ok(true));
        assert_eq!(hub.check_punch_only_packet(b, a, &mk_omtd(OMTD_KIND_P2P_SIGNAL, 7, 256)), Ok(true));
        // Small initial auth handshake data passes within 48 KiB budget.
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_DATA, 7, 4096)), Ok(true));
        // Sustained relay data beyond 48 KiB triggers clean Err(stream_id) close!
        assert_eq!(
            hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_DATA, 7, PUNCH_ONLY_MAX_HANDSHAKE_BYTES)),
            Err(7)
        );
        // Once exhausted, subsequent DATA or OPEN on the same stream must NEVER reset budget.
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_DATA, 7, 64)), Ok(false));
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_OPEN, 7, 4)), Ok(false));
        // Control packet flood on a fresh stream hits the control-packet cap and exhausts cleanly.
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_OPEN, 8, 4)), Ok(true));
        for _ in 1..PUNCH_ONLY_MAX_CTRL_PACKETS {
            assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_P2P_SIGNAL, 8, 32)), Ok(true));
        }
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_P2P_SIGNAL, 8, 32)), Err(8));
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_P2P_SIGNAL, 8, 32)), Ok(false));
        // SWITCH_P2P must allow BOTH directions (a->b and b->a) before transitioning
        // the stream to terminal Exhausted, while blocking any DATA after switch starts.
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_OPEN, 9, 4)), Ok(true));
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_SWITCH_P2P, 9, 0)), Ok(true));
        // Duplicate SWITCH_P2P and post-switch DATA from side A are dropped,
        // while peer B's pre-switch in-flight DATA still passes within budget!
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_SWITCH_P2P, 9, 0)), Ok(false));
        assert_eq!(hub.check_punch_only_packet(a, b, &mk_omtd(OMTD_KIND_DATA, 9, 64)), Ok(false));
        assert_eq!(hub.check_punch_only_packet(b, a, &mk_omtd(OMTD_KIND_DATA, 9, 64)), Ok(true));
        // Peer B's matching SWITCH_P2P MUST pass so P2P handoff completes on both ends!
        assert_eq!(hub.check_punch_only_packet(b, a, &mk_omtd(OMTD_KIND_SWITCH_P2P, 9, 0)), Ok(true));
        // After both sides switched, stream is terminal Exhausted.
        assert_eq!(hub.check_punch_only_packet(b, a, &mk_omtd(OMTD_KIND_SWITCH_P2P, 9, 0)), Ok(false));
        assert_eq!(hub.check_punch_only_packet(b, a, &mk_omtd(OMTD_KIND_DATA, 9, 64)), Ok(false));
    }
}
