//! Pure-Rust Tailscale DERP v2 & IP-DERP transport.
//!
//! Wire-compatible with official Tailscale `derper` servers AND China-friendly
//! self-hosted IP-DERP servers (bare IP + self-signed TLS without a formal
//! CA-signed domain HTTPS certificate, optionally pinned by SHA-256 cert digest
//! and/or custom SNI).
//!
//! Protocol summary (Tailscale DERP v2):
//! - HTTP/1.1 `GET /derp` with `Upgrade: DERP` / `Connection: Upgrade`
//! - Binary framing: `[1B frame_type][4B big-endian length][payload]`
//! - `0x01 FrameServerKey`: `"DERP\xf0\x9f\x94\x91"` (8B) + 32B Curve25519 key
//! - `0x02 FrameClientInfo`: 32B client pub + 24B nonce + NaCl box(`{"version":2,"canAckPings":true}`)
//! - `0x03 FrameServerInfo`: 24B nonce + NaCl box(server info JSON)
//! - `0x04 FrameSendPacket`: 32B dst pub + packet bytes (<= 64 KiB)
//! - `0x05 FrameRecvPacket`: 32B src pub + packet bytes
//! - `0x06 FrameKeepAlive`, `0x07 FrameNotePreferred`, `0x08 FramePeerGone`
//! - `0x12 FramePing` -> `0x13 FramePong`
//!
//! Over DERP packets we multiplex byte streams (`OMTD` 16-byte header) directly
//! into `tokio::io::DuplexStream`, which `omtc` and `omtn` bridge straight into
//! `WebSocketStream::from_raw_socket`. All terminal/catalog bytes stay protected
//! end-to-end by OMT's own Ed25519/P-384 + X25519 + AES-GCM + TOFU layer.

use futures_util::stream::{self, FusedStream, FuturesUnordered};
use futures_util::{Stream, StreamExt};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::Engine as _;
use omt_common::models::{DerpServerSpec, TailscaleEndpoint, MAX_DERP_SERVERS, parse_cert_sha256_pin};
use crate::{Endpoint, EndpointConfig, PathEvent, PathHandle, Role, SignalBlob, TransportKind};
use poly1305::{Poly1305, universal_hash::KeyInit as _};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_rustls::TlsConnector;
use url::Url;
use x25519_dalek::{PublicKey, StaticSecret};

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
const FRAME_HEALTH: u8 = 0x14;
const FRAME_RESTARTING: u8 = 0x15;

const MAX_DERP_FRAME_LEN: usize = 256 * 1024;
const MAX_PACKET_PAYLOAD: usize = 32 * 1024;
const DERP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DERP_DIAL_STAGGER: Duration = Duration::from_millis(250);
const DERP_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const DERP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(45);
const DERP_P2P_GATHER_TIMEOUT: Duration = Duration::from_secs(4);
const DERP_P2P_SIGNAL_TIMEOUT: Duration = Duration::from_secs(8);
const DERP_P2P_PUNCH_TIMEOUT: Duration = Duration::from_secs(4);
const DERP_P2P_SELECT_ACK_TIMEOUT: Duration = Duration::from_secs(6);
const DERP_P2P_SWITCH_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
const DERP_P2P_IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_P2P_SIGNAL_LEN: usize = 32 * 1024;
const P2P_BRIDGE_CHUNK: usize = 16 * 1024;
const MAX_CONCURRENT_P2P_NEGOTIATIONS: usize = 4;

// OMT reliable stream envelope inside DERP packets:
// [0..4]   magic "OMTD"
// [4]      kind (1=OPEN, 2=OPEN_ACK, 3=DATA, 4=CLOSE, 5=P2P_SIGNAL, 6=SWITCH_P2P)
// [5]      flags (0)
// [6..10]  stream_id (big-endian u32)
// [10..14] seq (big-endian u32)
// [14..16] reserved (0)
// [16..]   payload
const OMTD_MAGIC: &[u8; 4] = b"OMTD";
const OMTD_HEADER_LEN: usize = 16;
const OMTD_KIND_OPEN: u8 = 1;
const OMTD_KIND_OPEN_ACK: u8 = 2;
const OMTD_KIND_DATA: u8 = 3;
const OMTD_KIND_CLOSE: u8 = 4;
const OMTD_KIND_P2P_SIGNAL: u8 = 5;
const OMTD_KIND_SWITCH_P2P: u8 = 6;
const OMTD_OPEN_CAP_P2P: &[u8] = b"p2p2";
const P2P_NONCE_LEN: usize = 16;
const P2P_CAP_V2: u32 = 1;

/// Transport path selected for a Tailscale DERP / IP-DERP tunnel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DerpTunnelPath {
    /// Upgraded via DERP-signaled NAT traversal to a direct P2P path (TCP or UDP).
    Direct(TransportKind),
    /// Carried over the DERP / IP-DERP relay server URL.
    DerpRelay(String),
}

impl DerpTunnelPath {
    pub fn label(&self) -> &'static str {
        match self {
            DerpTunnelPath::Direct(TransportKind::Tcp) => "p2p-tcp",
            DerpTunnelPath::Direct(TransportKind::Udp) => "p2p-udp",
            DerpTunnelPath::DerpRelay(_) => "derp-relay",
        }
    }

    pub fn is_direct_p2p(&self) -> bool {
        matches!(self, DerpTunnelPath::Direct(_))
    }
}

/// Established client-side (`omtn`) tunnel negotiated via Tailscale DERP / IP-DERP.
/// Starts immediately over DERP and transparently upgrades to direct P2P after
/// device-side visitor authentication completes (observable via `path_rx`).
pub struct DerpTunnel {
    pub stream: DuplexStream,
    pub path: DerpTunnelPath,
    pub path_rx: tokio::sync::watch::Receiver<DerpTunnelPath>,
    health: tunnel::DerpTunnelHealth,
}

impl DerpTunnel {
    /// Handle for reporting relay-path unresponsiveness observed above the tunnel
    /// (for example WebSocket idle or send timeouts).
    pub fn health_handle(&self) -> DerpTunnelHealth {
        self.health.clone()
    }
}

/// Normalize a DERP URL to its canonical `scheme://host:port` origin key for
/// binding per-relay shared secrets (returns `None` for non-HTTPS URLs).
pub fn canonical_derp_origin(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default().unwrap_or(443);
    Some(format!("https://{host}:{port}"))
}

/// Tuning options for DERP-signaled P2P upgrade, STUN discovery, and built-in
/// `omts` DERP authentication (`account` / `token` policies).
#[derive(Clone)]
pub struct DerpTunnelOptions {
    /// Attempt STUN + Direct-TCP / WebRTC UDP hole-punching over encrypted DERP
    /// signaling before falling back to the DERP relay.
    pub p2p_enabled: bool,
    /// Optional explicit STUN server override; when `None`, uses the connected
    /// DERP server's IP with `DerpServerSpec.stun_port` (default 3478, disabled if 0).
    pub stun_override: Option<SocketAddr>,
    /// Per-origin shared secrets for `omts --derp-policy=token` servers, keyed by
    /// canonical `https://host:port` (`canonical_derp_origin`). Secrets are ONLY
    /// sent over verified TLS (CA-verified HTTPS or SHA-256-pinned IP-DERP) to
    /// the matching origin — never over plaintext HTTP or to third-party relays.
    pub derp_tokens_by_origin: HashMap<String, String>,
    /// Optional pre-registered Curve25519 client keypair (used when dialing an
    /// `omts --derp-policy=account` DERP server after calling `derp-register`).
    pub client_keypair: Option<DerpKeypair>,
    /// Optional reconnect notification: signaled before each listener reconnect
    /// attempt so `omtc` can re-register its node key immediately after `omts` restarts.
    pub reconnect_notify: Option<Arc<tokio::sync::Notify>>,
}

impl DerpTunnelOptions {
    fn token_for(&self, server: &DerpServerSpec) -> Option<&str> {
        let origin = canonical_derp_origin(&server.url)?;
        self.derp_tokens_by_origin.get(&origin).map(String::as_str)
    }
}

impl std::fmt::Debug for DerpTunnelOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DerpTunnelOptions")
            .field("p2p_enabled", &self.p2p_enabled)
            .field("stun_override", &self.stun_override)
            .field("derp_token_origins", &self.derp_tokens_by_origin.len())
            .field("client_keypair", &self.client_keypair.as_ref().map(|kp| kp.node_key_string()))
            .finish()
    }
}

impl Default for DerpTunnelOptions {
    fn default() -> Self {
        Self {
            p2p_enabled: true,
            stun_override: None,
            derp_tokens_by_origin: HashMap::new(),
            client_keypair: None,
            reconnect_notify: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct DerpP2pEnvelope {
    stream_id: u32,
    role: u8,
    nonce: [u8; P2P_NONCE_LEN],
    caps: u32,
    signal: DerpP2pSignal,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DerpP2pSignal {
    Ready,
    Offer(Option<SignalBlob>),
    Answer(Option<SignalBlob>),
    Select { direct: bool },
    SelectAck { direct: bool },
}

const P2P_ROLE_CONTROLLING: u8 = 0;
const P2P_ROLE_ANSWERING: u8 = 1;

fn seal_p2p_signal(
    keypair: &DerpKeypair,
    peer_pub: &[u8; 32],
    stream_id: u32,
    role: u8,
    session_nonce: [u8; P2P_NONCE_LEN],
    signal: DerpP2pSignal,
) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(&DerpP2pEnvelope {
        stream_id,
        role,
        nonce: session_nonce,
        caps: P2P_CAP_V2,
        signal,
    })
    .map_err(|e| format!("encode DERP P2P signal: {e}"))?;
    let mut nonce = [0u8; 24];
    getrandom::fill(&mut nonce).map_err(|e| format!("RNG error: {e}"))?;
    let sealed = nacl_box_seal(&json, &nonce, peer_pub, keypair.secret_bytes())?;
    let total = 24 + sealed.len();
    if total > MAX_P2P_SIGNAL_LEN {
        return Err(format!("DERP P2P signal too large ({total} bytes)"));
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

fn open_p2p_signal(
    keypair: &DerpKeypair,
    peer_pub: &[u8; 32],
    stream_id: u32,
    expected_role: u8,
    expected_nonce: [u8; P2P_NONCE_LEN],
    raw: &[u8],
) -> Result<DerpP2pSignal, String> {
    if raw.len() < 24 + 16 || raw.len() > MAX_P2P_SIGNAL_LEN {
        return Err("invalid DERP P2P signal length".into());
    }
    let nonce: [u8; 24] = raw[0..24].try_into().unwrap();
    let plain = nacl_box_open(&raw[24..], &nonce, peer_pub, keypair.secret_bytes())
        .map_err(|e| format!("DERP P2P signal auth failed: {e}"))?;
    let env: DerpP2pEnvelope =
        serde_json::from_slice(&plain).map_err(|_| "invalid DERP P2P signal JSON")?;
    if env.stream_id != stream_id
        || env.role != expected_role
        || env.nonce != expected_nonce
        || env.caps != P2P_CAP_V2
    {
        return Err("DERP P2P signal stream/role/nonce/caps mismatch".into());
    }
    match &env.signal {
        DerpP2pSignal::Offer(Some(blob)) | DerpP2pSignal::Answer(Some(blob)) => {
            crate::signal::validate_signal_blob(blob)
                .map_err(|e| format!("invalid DERP P2P SignalBlob: {e}"))?;
        }
        _ => {}
    }
    Ok(env.signal)
}

fn parse_open_ack_p2p_nonce(body: &[u8]) -> Option<[u8; P2P_NONCE_LEN]> {
    if body.len() == OMTD_OPEN_CAP_P2P.len() + P2P_NONCE_LEN
        && &body[..OMTD_OPEN_CAP_P2P.len()] == OMTD_OPEN_CAP_P2P
    {
        let mut nonce = [0u8; P2P_NONCE_LEN];
        nonce.copy_from_slice(&body[OMTD_OPEN_CAP_P2P.len()..]);
        Some(nonce)
    } else {
        None
    }
}

fn encode_open_ack_p2p_body(nonce: [u8; P2P_NONCE_LEN]) -> Vec<u8> {
    let mut out = Vec::with_capacity(OMTD_OPEN_CAP_P2P.len() + P2P_NONCE_LEN);
    out.extend_from_slice(OMTD_OPEN_CAP_P2P);
    out.extend_from_slice(&nonce);
    out
}

/// Resolve independent IPv4 and IPv6 STUN servers for a DERP node, honoring
/// `stun_override`, `stun_port == Some(0)` (disabled), and `ipv4`/`ipv6 == "none"`,
/// without letting the DERP HTTPS TCP winner suppress the other address family.
async fn resolve_effective_stun_servers(
    spec: &DerpServerSpec,
    peer_ip: Option<IpAddr>,
    stun_override: Option<SocketAddr>,
) -> (Option<SocketAddr>, Option<SocketAddr>) {
    if let Some(addr) = stun_override {
        return (Some(addr), None);
    }
    if spec.stun_port == Some(0) {
        return (None, None);
    }
    let port = spec.stun_port.unwrap_or(3478);
    let v4_disabled = spec
        .ipv4
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
    let v6_disabled = spec
        .ipv6
        .as_deref()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));

    let mut v4: Option<Ipv4Addr> = if v4_disabled {
        None
    } else {
        spec.ipv4
            .as_deref()
            .and_then(|s| s.trim().parse::<Ipv4Addr>().ok())
            .or(match peer_ip {
                Some(IpAddr::V4(ip)) => Some(ip),
                _ => None,
            })
    };
    let mut v6: Option<Ipv6Addr> = if v6_disabled {
        None
    } else {
        spec.ipv6
            .as_deref()
            .and_then(|s| s.trim().trim_matches(|c| c == '[' || c == ']').parse::<Ipv6Addr>().ok())
            .or(match peer_ip {
                Some(IpAddr::V6(ip)) => Some(ip),
                _ => None,
            })
    };

    if (!v4_disabled && v4.is_none()) || (!v6_disabled && v6.is_none()) {
        if let Ok(parsed) = Url::parse(&spec.url) {
            if let Some(host) = parsed.host_str() {
                let bare = host.trim_matches(|c| c == '[' || c == ']');
                if let Ok(ip) = bare.parse::<IpAddr>() {
                    match ip {
                        IpAddr::V4(ip4) if !v4_disabled && v4.is_none() => v4 = Some(ip4),
                        IpAddr::V6(ip6) if !v6_disabled && v6.is_none() => v6 = Some(ip6),
                        _ => {}
                    }
                } else if let Ok(Ok(addrs)) = tokio::time::timeout(
                    Duration::from_millis(1500),
                    tokio::net::lookup_host((bare, port)),
                )
                .await
                {
                    for addr in addrs {
                        match addr.ip() {
                            IpAddr::V4(ip4) if !v4_disabled && v4.is_none() => v4 = Some(ip4),
                            IpAddr::V6(ip6) if !v6_disabled && v6.is_none() => v6 = Some(ip6),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    match (
        v4.map(|ip| SocketAddr::new(IpAddr::V4(ip), port)),
        v6.map(|ip| SocketAddr::new(IpAddr::V6(ip), port)),
    ) {
        (Some(a), b) => (Some(a), b),
        (None, Some(b)) => (Some(b), None),
        (None, None) => (None, None),
    }
}

struct EndpointGuard(Option<(Endpoint, PathHandle)>);

impl Drop for EndpointGuard {
    fn drop(&mut self) {
        if let Some((endpoint, _)) = self.0.take() {
            tokio::spawn(async move {
                endpoint.close().await;
            });
        }
    }
}

async fn wait_p2p_open(path: &mut PathHandle) -> bool {
    let deadline = tokio::time::Instant::now() + DERP_P2P_PUNCH_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        match tokio::time::timeout(remaining, path.next()).await {
            Ok(Some(PathEvent::Open)) => return true,
            Ok(Some(PathEvent::Failed(_))) | Ok(None) | Err(_) => return false,
            Ok(Some(_)) => {}
        }
    }
}

struct HandshakeGuard {
    inner: Option<(tokio_util::sync::CancellationToken, tokio::task::JoinHandle<()>)>,
}

impl HandshakeGuard {
    fn new(
        stop: tokio_util::sync::CancellationToken,
        reader: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            inner: Some((stop, reader)),
        }
    }

    fn disarm(mut self) -> (tokio_util::sync::CancellationToken, tokio::task::JoinHandle<()>) {
        self.inner.take().expect("HandshakeGuard already disarmed")
    }
}

impl Drop for HandshakeGuard {
    fn drop(&mut self) {
        if let Some((stop, reader)) = self.inner.take() {
            stop.cancel();
            reader.abort();
        }
    }
}

enum DerpOutMsg {
    Frame(u8, Vec<u8>),
    /// Write the frame and explicitly flush the underlying DERP transport before
    /// resolving the ack channel so cutover never closes DERP with tail bytes queued.
    FlushedFrame(u8, Vec<u8>, oneshot::Sender<Result<(), String>>),
}

enum InboundStop {
    PeerSwitched,
    Closed,
}

async fn bridge_p2p_direct(
    pipe: DuplexStream,
    endpoint: Endpoint,
    mut path: PathHandle,
    stream_id: u32,
    transport: TransportKind,
) {
    // Run read & write directions independently so bidirectional backpressure on
    // `DuplexStream` can never stall the reverse direction.
    let (mut pipe_read, mut pipe_write) = tokio::io::split(pipe);
    let stop = tokio_util::sync::CancellationToken::new();

    let tx_ep = endpoint.clone();
    let tx_stop = stop.clone();
    let tx_task = tokio::spawn(async move {
        let mut chunk = vec![0u8; P2P_BRIDGE_CHUNK];
        let mut exit_reason: Option<String> = None;
        loop {
            let count = tokio::select! {
                _ = tx_stop.cancelled() => break,
                res = pipe_read.read(&mut chunk) => match res {
                    Ok(0) => break,
                    Err(err) => {
                        exit_reason = Some(format!("local pipe read error: {err}"));
                        break;
                    }
                    Ok(n) => n,
                }
            };
            let send_res = tokio::select! {
                _ = tx_stop.cancelled() => break,
                r = tokio::time::timeout(
                    DERP_P2P_IO_TIMEOUT,
                    tx_ep.send_frame(chunk[..count].to_vec()),
                ) => r,
            };
            match send_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    exit_reason = Some(format!("p2p send error: {err}"));
                    break;
                }
                Err(_) => {
                    exit_reason = Some(format!("p2p send timed out after {DERP_P2P_IO_TIMEOUT:?}"));
                    break;
                }
            }
        }
        tx_stop.cancel();
        exit_reason
    });

    let rx_stop = stop.clone();
    let rx_task = tokio::spawn(async move {
        let mut exit_reason: Option<String> = None;
        loop {
            let next = tokio::select! {
                _ = rx_stop.cancelled() => break,
                n = path.next() => n,
            };
            match next {
                Some(PathEvent::Frame(frame)) => {
                    let write_res = tokio::select! {
                        _ = rx_stop.cancelled() => break,
                        r = tokio::time::timeout(DERP_P2P_IO_TIMEOUT, pipe_write.write_all(&frame)) => r,
                    };
                    match write_res {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            exit_reason = Some(format!("local pipe write error: {err}"));
                            break;
                        }
                        Err(_) => {
                            exit_reason = Some(format!("local pipe write timed out after {DERP_P2P_IO_TIMEOUT:?}"));
                            break;
                        }
                    }
                }
                Some(PathEvent::Failed(reason)) => {
                    exit_reason = Some(format!("p2p path failed: {reason}"));
                    break;
                }
                None => {
                    exit_reason = Some("p2p path closed".into());
                    break;
                }
                Some(_) => {}
            }
        }
        rx_stop.cancel();
        let _ = pipe_write.shutdown().await;
        exit_reason
    });

    let (tx_res, rx_res) = tokio::join!(tx_task, rx_task);
    let reason = rx_res
        .ok()
        .flatten()
        .or_else(|| tx_res.ok().flatten());
    if let Some(reason) = reason {
        tracing::info!(
            stream_id,
            transport = transport.as_str(),
            %reason,
            "direct P2P stream bridge ended"
        );
    }
    endpoint.close().await;
}

/// Curve25519 keypair used to identify an `omtc` or `omtn` node on DERP.
#[derive(Clone)]
pub struct DerpKeypair {
    secret: [u8; 32],
    public: [u8; 32],
}

impl DerpKeypair {
    pub fn generate() -> Self {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).expect("OS RNG unavailable");
        Self::from_secret(secret)
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        let sk = StaticSecret::from(secret);
        let pk = PublicKey::from(&sk);
        Self {
            secret,
            public: *pk.as_bytes(),
        }
    }

    pub fn secret_bytes(&self) -> &[u8; 32] {
        &self.secret
    }

    pub fn public_bytes(&self) -> &[u8; 32] {
        &self.public
    }

    pub fn node_key_string(&self) -> String {
        omt_common::models::format_derp_node_key(&self.public)
    }
}

/// Result of probing a DERP or IP-DERP server (`omtc tailscale test` & UI test button).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DerpProbeResult {
    pub ok: bool,
    pub url: String,
    pub rtt_ms: Option<u64>,
    pub server_key: Option<String>,
    /// Leaf TLS certificate SHA-256 fingerprint (`SHA256:<base64>`), useful
    /// for pinning self-signed IP-DERP servers.
    pub cert_sha256: Option<String>,
    pub ip_derp: bool,
    pub error: Option<String>,
}

// ============================================================================
// Pure-Rust NaCl crypto_box (X25519 + HSalsa20 + XSalsa20 + Poly1305)
// Matches Go `golang.org/x/crypto/nacl/box` and Tailscale `key.NodePrivate`.
// ============================================================================

const SIGMA: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

#[inline]
fn quarter_round(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    x[b] ^= x[a].wrapping_add(x[d]).rotate_left(7);
    x[c] ^= x[b].wrapping_add(x[a]).rotate_left(9);
    x[d] ^= x[c].wrapping_add(x[b]).rotate_left(13);
    x[a] ^= x[d].wrapping_add(x[c]).rotate_left(18);
}

fn salsa20_rounds(x: &mut [u32; 16]) {
    for _ in 0..10 {
        // Column rounds
        quarter_round(x, 0, 4, 8, 12);
        quarter_round(x, 5, 9, 13, 1);
        quarter_round(x, 10, 14, 2, 6);
        quarter_round(x, 15, 3, 7, 11);
        // Row rounds
        quarter_round(x, 0, 1, 2, 3);
        quarter_round(x, 5, 6, 7, 4);
        quarter_round(x, 10, 11, 8, 9);
        quarter_round(x, 15, 12, 13, 14);
    }
}

fn read_u32_le(slice: &[u8]) -> u32 {
    u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
}

fn hsalsa20(key: &[u8; 32], input: &[u8; 16]) -> [u8; 32] {
    let mut x = [
        SIGMA[0],
        read_u32_le(&key[0..4]),
        read_u32_le(&key[4..8]),
        read_u32_le(&key[8..12]),
        read_u32_le(&key[12..16]),
        SIGMA[1],
        read_u32_le(&input[0..4]),
        read_u32_le(&input[4..8]),
        read_u32_le(&input[8..12]),
        read_u32_le(&input[12..16]),
        SIGMA[2],
        read_u32_le(&key[16..20]),
        read_u32_le(&key[20..24]),
        read_u32_le(&key[24..28]),
        read_u32_le(&key[28..32]),
        SIGMA[3],
    ];
    salsa20_rounds(&mut x);
    let words = [x[0], x[5], x[10], x[15], x[6], x[7], x[8], x[9]];
    let mut out = [0u8; 32];
    for (i, w) in words.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn salsa20_block(key: &[u8; 32], nonce8: &[u8; 8], counter: u64) -> [u8; 64] {
    let init = [
        SIGMA[0],
        read_u32_le(&key[0..4]),
        read_u32_le(&key[4..8]),
        read_u32_le(&key[8..12]),
        read_u32_le(&key[12..16]),
        SIGMA[1],
        read_u32_le(&nonce8[0..4]),
        read_u32_le(&nonce8[4..8]),
        counter as u32,
        (counter >> 32) as u32,
        SIGMA[2],
        read_u32_le(&key[16..20]),
        read_u32_le(&key[20..24]),
        read_u32_le(&key[24..28]),
        read_u32_le(&key[28..32]),
        SIGMA[3],
    ];
    let mut x = init;
    salsa20_rounds(&mut x);
    let mut out = [0u8; 64];
    for i in 0..16 {
        let v = x[i].wrapping_add(init[i]);
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

fn nacl_box_shared_key(our_secret: &[u8; 32], peer_public: &[u8; 32]) -> Result<[u8; 32], String> {
    let sk = StaticSecret::from(*our_secret);
    let pk = PublicKey::from(*peer_public);
    let shared = sk.diffie_hellman(&pk);
    if !shared.was_contributory() {
        return Err("non-contributory X25519 public key".into());
    }
    Ok(hsalsa20(shared.as_bytes(), &[0u8; 16]))
}

/// NaCl `box.Seal`: returns `tag (16B) || ciphertext`.
pub fn nacl_box_seal(
    plaintext: &[u8],
    nonce: &[u8; 24],
    peer_public: &[u8; 32],
    our_secret: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let shared_key = nacl_box_shared_key(our_secret, peer_public)?;
    let subkey = hsalsa20(&shared_key, nonce[0..16].try_into().unwrap());
    let iv: [u8; 8] = nonce[16..24].try_into().unwrap();

    let first_block = salsa20_block(&subkey, &iv, 0);
    let mut poly_key = [0u8; 32];
    poly_key.copy_from_slice(&first_block[0..32]);

    let mut ciphertext = vec![0u8; plaintext.len()];
    let mut offset = 0usize;
    // First 32 bytes of plaintext use the second half of block 0.
    let first_chunk = plaintext.len().min(32);
    for i in 0..first_chunk {
        ciphertext[i] = plaintext[i] ^ first_block[32 + i];
    }
    offset += first_chunk;

    let mut counter = 1u64;
    while offset < plaintext.len() {
        let block = salsa20_block(&subkey, &iv, counter);
        counter += 1;
        let chunk = (plaintext.len() - offset).min(64);
        for i in 0..chunk {
            ciphertext[offset + i] = plaintext[offset + i] ^ block[i];
        }
        offset += chunk;
    }

    let poly = Poly1305::new((&poly_key).into());
    let tag = poly.compute_unpadded(&ciphertext);
    let mut out = Vec::with_capacity(16 + ciphertext.len());
    out.extend_from_slice(tag.as_slice());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// NaCl `box.Open`: verifies Poly1305 tag in constant time before decrypting.
pub fn nacl_box_open(
    boxed: &[u8],
    nonce: &[u8; 24],
    peer_public: &[u8; 32],
    our_secret: &[u8; 32],
) -> Result<Vec<u8>, String> {
    if boxed.len() < 16 {
        return Err("NaCl box too short".into());
    }
    let (tag_bytes, ciphertext) = boxed.split_at(16);
    let shared_key = nacl_box_shared_key(our_secret, peer_public)?;
    let subkey = hsalsa20(&shared_key, nonce[0..16].try_into().unwrap());
    let iv: [u8; 8] = nonce[16..24].try_into().unwrap();

    let first_block = salsa20_block(&subkey, &iv, 0);
    let mut poly_key = [0u8; 32];
    poly_key.copy_from_slice(&first_block[0..32]);

    let poly = Poly1305::new((&poly_key).into());
    let expected = poly.compute_unpadded(ciphertext);
    if expected.as_slice().ct_eq(tag_bytes).unwrap_u8() != 1 {
        return Err("NaCl box authentication failed".into());
    }

    let mut plaintext = vec![0u8; ciphertext.len()];
    let first_chunk = ciphertext.len().min(32);
    for i in 0..first_chunk {
        plaintext[i] = ciphertext[i] ^ first_block[32 + i];
    }
    let mut offset = first_chunk;
    let mut counter = 1u64;
    while offset < ciphertext.len() {
        let block = salsa20_block(&subkey, &iv, counter);
        counter += 1;
        let chunk = (ciphertext.len() - offset).min(64);
        for i in 0..chunk {
            plaintext[offset + i] = ciphertext[offset + i] ^ block[i];
        }
        offset += chunk;
    }
    Ok(plaintext)
}

/// Discovery and certificate selection must identify the same URL as the handshake.
pub fn derp_upgrade_url(raw: &str) -> Result<Url, String> {
    let mut url = Url::parse(raw.trim()).map_err(|e| format!("invalid DERP URL: {e}"))?;
    let path = url.path().trim_end_matches('/');
    let base = path.strip_suffix("/derp").unwrap_or(path);
    url.set_path(&format!("{base}/derp"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn encode_omtd_packet(kind: u8, stream_id: u32, seq: u32, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(OMTD_HEADER_LEN + payload.len());
    buf.extend_from_slice(OMTD_MAGIC);
    buf.push(kind);
    buf.push(0);
    buf.extend_from_slice(&stream_id.to_be_bytes());
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(payload);
    buf
}

fn decode_omtd_packet(pkt: &[u8]) -> Option<(u8, u32, u32, &[u8])> {
    if pkt.len() < OMTD_HEADER_LEN || &pkt[0..4] != OMTD_MAGIC {
        return None;
    }
    let kind = pkt[4];
    let stream_id = u32::from_be_bytes([pkt[6], pkt[7], pkt[8], pkt[9]]);
    let seq = u32::from_be_bytes([pkt[10], pkt[11], pkt[12], pkt[13]]);
    Some((kind, stream_id, seq, &pkt[OMTD_HEADER_LEN..]))
}

fn encode_send_packet(dst_key: &[u8; 32], packet: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + packet.len());
    out.extend_from_slice(dst_key);
    out.extend_from_slice(packet);
    out
}

mod discovery;
mod listener;
mod transport;
mod tunnel;

pub use discovery::{parse_derp_txt_records, resolve_derp_servers};
pub use listener::{IncomingDerpStream, spawn_derp_listeners, spawn_derp_listeners_with_options, spawn_derp_listeners_with_ready};
pub use transport::{probe_derp_server, probe_derp_server_with_token};
pub use tunnel::{
    connect_derp_tunnel, connect_derp_tunnel_with_options, connect_derp_tunnel_with_setup,
    DerpTunnelHealth,
};

use discovery::*;
use transport::*;
#[cfg(test)]
use listener::{derp_retry_backoff, refresh_derp_listeners, spawn_single_derp_listener};

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn nacl_box_matches_rfc_djb_vector() {
        // Official NaCl crypto_box test vector (DJB NaCl / libsodium / Go nacl/box).
        let alice_sk: [u8; 32] = [
            0x77, 0x07, 0x6d, 0x0a, 0x73, 0x18, 0xa5, 0x7d, 0x3c, 0x16, 0xc1, 0x72, 0x51, 0xb2,
            0x66, 0x45, 0xdf, 0x4c, 0x2f, 0x87, 0xeb, 0xc0, 0x99, 0x2a, 0xb1, 0x77, 0xfb, 0xa5,
            0x1d, 0xb9, 0x2c, 0x2a,
        ];
        let bob_pk: [u8; 32] = [
            0xde, 0x9e, 0xdb, 0x7d, 0x7b, 0x7d, 0xc1, 0xb4, 0xd3, 0x5b, 0x61, 0xc2, 0xec, 0xe4,
            0x35, 0x37, 0x3f, 0x83, 0x43, 0xc8, 0x5b, 0x78, 0x67, 0x4d, 0xad, 0xfc, 0x7e, 0x14,
            0x6f, 0x88, 0x2b, 0x4f,
        ];
        let bob_sk: [u8; 32] = [
            0x5d, 0xab, 0x08, 0x7e, 0x62, 0x4a, 0x8a, 0x4b, 0x79, 0xe1, 0x7f, 0x8b, 0x83, 0x80,
            0x0e, 0xe6, 0x6f, 0x3b, 0xb1, 0x29, 0x26, 0x18, 0xb6, 0xfd, 0x1c, 0x2f, 0x8b, 0x27,
            0xff, 0x88, 0xe0, 0xeb,
        ];
        let alice_pk: [u8; 32] = [
            0x85, 0x20, 0xf0, 0x09, 0x89, 0x30, 0xa7, 0x54, 0x74, 0x8b, 0x7d, 0xdc, 0xb4, 0x3e,
            0xf7, 0x5a, 0x0d, 0xbf, 0x3a, 0x0d, 0x26, 0x38, 0x1a, 0xf4, 0xeb, 0xa4, 0xa9, 0x8e,
            0xaa, 0x9b, 0x4e, 0x6a,
        ];
        let nonce: [u8; 24] = [
            0x69, 0x69, 0x6e, 0xe9, 0x55, 0xb6, 0x2b, 0x73, 0xcd, 0x62, 0xbd, 0xa8, 0x75, 0xfc,
            0x73, 0xd6, 0x82, 0x19, 0xe0, 0x03, 0x6b, 0x7a, 0x0b, 0x37,
        ];
        let msg: Vec<u8> = vec![
            0xbe, 0x07, 0x5f, 0xc5, 0x3c, 0x81, 0xf2, 0xd5, 0xcf, 0x14, 0x13, 0x16, 0xeb, 0xeb,
            0x0c, 0x7b, 0x52, 0x28, 0xc5, 0x2a, 0x4c, 0x62, 0xcb, 0xd4, 0x4b, 0x66, 0x84, 0x9b,
            0x64, 0x24, 0x4f, 0xfc, 0xe5, 0xec, 0xba, 0xaf, 0x33, 0xbd, 0x75, 0x1a, 0x1a, 0xc7,
            0x28, 0xd4, 0x5e, 0x6c, 0x61, 0x29, 0x6c, 0xdc, 0x3c, 0x01, 0x23, 0x35, 0x61, 0xf4,
            0x1d, 0xb6, 0x6c, 0xce, 0x31, 0x4a, 0xdb, 0x31, 0x0e, 0x3b, 0xe8, 0x25, 0x0c, 0x46,
            0xf0, 0x6d, 0xce, 0xea, 0x3a, 0x7f, 0xa1, 0x34, 0x80, 0x57, 0xe2, 0xf6, 0x55, 0x6a,
            0xd6, 0xb1, 0x31, 0x8a, 0x02, 0x4a, 0x83, 0x8f, 0x21, 0xaf, 0x1f, 0xde, 0x04, 0x89,
            0x77, 0xeb, 0x48, 0xf5, 0x9f, 0xfd, 0x49, 0x24, 0xca, 0x1c, 0x60, 0x90, 0x2e, 0x52,
            0xf0, 0xa0, 0x89, 0xbc, 0x76, 0x89, 0x70, 0x40, 0xe0, 0x82, 0xf9, 0x37, 0x76, 0x38,
            0x48, 0x64, 0x5e, 0x07, 0x05,
        ];
        let expected_box: Vec<u8> = vec![
            0xf3, 0xff, 0xc7, 0x70, 0x3f, 0x94, 0x00, 0xe5, 0x2a, 0x7d, 0xfb, 0x4b, 0x3d, 0x33,
            0x05, 0xd9, 0x8e, 0x99, 0x3b, 0x9f, 0x48, 0x68, 0x12, 0x73, 0xc2, 0x96, 0x50, 0xba,
            0x32, 0xfc, 0x76, 0xce, 0x48, 0x33, 0x2e, 0xa7, 0x16, 0x4d, 0x96, 0xa4, 0x47, 0x6f,
            0xb8, 0xc5, 0x31, 0xa1, 0x18, 0x6a, 0xc0, 0xdf, 0xc1, 0x7c, 0x98, 0xdc, 0xe8, 0x7b,
            0x4d, 0xa7, 0xf0, 0x11, 0xec, 0x48, 0xc9, 0x72, 0x71, 0xd2, 0xc2, 0x0f, 0x9b, 0x92,
            0x8f, 0xe2, 0x27, 0x0d, 0x6f, 0xb8, 0x63, 0xd5, 0x17, 0x38, 0xb4, 0x8e, 0xee, 0xe3,
            0x14, 0xa7, 0xcc, 0x8a, 0xb9, 0x32, 0x16, 0x45, 0x48, 0xe5, 0x26, 0xae, 0x90, 0x22,
            0x43, 0x68, 0x51, 0x7a, 0xcf, 0xea, 0xbd, 0x6b, 0xb3, 0x73, 0x2b, 0xc0, 0xe9, 0xda,
            0x99, 0x83, 0x2b, 0x61, 0xca, 0x01, 0xb6, 0xde, 0x56, 0x24, 0x4a, 0x9e, 0x88, 0xd5,
            0xf9, 0xb3, 0x79, 0x73, 0xf6, 0x22, 0xa4, 0x3d, 0x14, 0xa6, 0x59, 0x9b, 0x1f, 0x65,
            0x4c, 0xb4, 0x5a, 0x74, 0xe3, 0x55, 0xa5,
        ];
        let sealed = nacl_box_seal(&msg, &nonce, &bob_pk, &alice_sk).unwrap();
        assert_eq!(sealed, expected_box, "NaCl box.Seal must match official DJB vector");
        let opened = nacl_box_open(&sealed, &nonce, &alice_pk, &bob_sk).unwrap();
        assert_eq!(opened, msg, "NaCl box.Open must recover exact plaintext");
    }

    #[test]
    fn nacl_box_rejects_low_order_x25519_public_keys() {
        let kp = DerpKeypair::generate();
        let nonce = [0x11u8; 24];
        let low_order_keys: [[u8; 32]; 2] = [
            [0u8; 32],
            [
                0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1,
                0x9f, 0xc4, 0x6a, 0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62,
                0x05, 0x16, 0x5f, 0x49, 0xb8, 0x00,
            ],
        ];
        for bad_pk in &low_order_keys {
            assert!(nacl_box_seal(b"hello", &nonce, bad_pk, kp.secret_bytes()).is_err());
            assert!(nacl_box_open(&[0u8; 32], &nonce, bad_pk, kp.secret_bytes()).is_err());
        }
    }

    #[test]
    fn open_p2p_signal_enforces_nonce_and_candidate_caps() {
        let a = DerpKeypair::generate();
        let b = DerpKeypair::generate();
        let good_nonce = [0x42u8; P2P_NONCE_LEN];
        let bad_nonce = [0x99u8; P2P_NONCE_LEN];
        let valid_blob = SignalBlob {
            ufrag: "u1".into(),
            pwd: "p1".into(),
            fingerprint: "sha-256 AA:BB".into(),
            candidates: vec!["candidate:1 1 udp 2130706431 192.168.1.2 5000 typ host".into()],
            stun_hint: None,
            downlink_acked: None,
            downlink_3b: None,
            downlink_base: None,
            switch_dwell_ms: None,
            switch_dwell_ack_ms: None,
            tcp_candidates: vec![],
            tcp_proto: None,
            net_kind: None,
        };
        let sealed = seal_p2p_signal(
            &a,
            b.public_bytes(),
            7,
            P2P_ROLE_CONTROLLING,
            good_nonce,
            DerpP2pSignal::Offer(Some(valid_blob.clone())),
        )
        .unwrap();
        assert!(open_p2p_signal(&b, a.public_bytes(), 7, P2P_ROLE_CONTROLLING, good_nonce, &sealed).is_ok());
        assert!(open_p2p_signal(&b, a.public_bytes(), 7, P2P_ROLE_CONTROLLING, bad_nonce, &sealed).is_err());

        // >8 TCP candidates must be rejected BEFORE reaching Endpoint::apply_remote.
        let mut oversized = valid_blob;
        oversized.tcp_candidates = (1..=10)
            .map(|p| format!("host 127.0.0.1:{}", 5000 + p))
            .collect();
        let bad_sealed = seal_p2p_signal(
            &a,
            b.public_bytes(),
            7,
            P2P_ROLE_CONTROLLING,
            good_nonce,
            DerpP2pSignal::Offer(Some(oversized)),
        )
        .unwrap();
        assert!(open_p2p_signal(&b, a.public_bytes(), 7, P2P_ROLE_CONTROLLING, good_nonce, &bad_sealed).is_err());
    }

    fn test_tls_acceptor() -> (tokio_rustls::TlsAcceptor, String) {
        use tokio_rustls::TlsAcceptor;
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let cert_der = cert.cert.der().clone();
        let cert_sha256 = format_cert_sha256(&Sha256::digest(cert_der.as_ref()).into());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()),
        );
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
        (TlsAcceptor::from(Arc::new(tls_cfg)), cert_sha256)
    }

    async fn read_test_upgrade(stream: &mut (impl AsyncRead + Unpin)) -> String {
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        String::from_utf8(request).unwrap()
    }

    async fn spawn_in_memory_ip_derp_server() -> (
        String,
        String,
        tokio_util::sync::CancellationToken,
        tokio::task::JoinHandle<()>,
    ) {
        let (acceptor, cert_sha256) = test_tls_acceptor();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_kp = DerpKeypair::generate();
        let peers = Arc::new(Mutex::new(HashMap::new()));
        let cancel = tokio_util::sync::CancellationToken::new();
        let cancel_bg = cancel.clone();

        let srv_handle = tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            loop {
                let accepted = tokio::select! {
                    _ = cancel_bg.cancelled() => break,
                    res = listener.accept() => res,
                };
                let Ok((tcp, _)) = accepted else {
                    break;
                };
                let acceptor = acceptor.clone();
                let skp = server_kp.clone();
                let peers = peers.clone();
                let conn_cancel = cancel_bg.clone();
                conns.spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else { return };
                    let mut req = Vec::new();
                    let mut b = [0u8; 1];
                    while !req.ends_with(b"\r\n\r\n") {
                        if tls.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        req.push(b[0]);
                    }
                    // Reverse-proxy mounts on one TLS origin route to independent relays.
                    let mount = req.split(|b| *b == b' ').nth(1).unwrap().to_vec();
                    let _ = tls
                        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: DERP\r\nConnection: Upgrade\r\n\r\n")
                        .await;
                    let mut sk_frame = Vec::with_capacity(40);
                    sk_frame.extend_from_slice(DERP_MAGIC);
                    sk_frame.extend_from_slice(skp.public_bytes());
                    if write_derp_frame(&mut tls, FRAME_SERVER_KEY, &sk_frame).await.is_err() {
                        return;
                    }
                    let Ok((ftype, payload)) = read_derp_frame(&mut tls).await else { return };
                    if ftype != FRAME_CLIENT_INFO || payload.len() < 32 + 24 + 16 {
                        return;
                    }
                    let client_pub: [u8; 32] = payload[0..32].try_into().unwrap();
                    let c_nonce: [u8; 24] = payload[32..56].try_into().unwrap();
                    if nacl_box_open(&payload[56..], &c_nonce, &client_pub, skp.secret_bytes()).is_err() {
                        return;
                    }
                    let mut s_nonce = [0u8; 24];
                    let _ = getrandom::fill(&mut s_nonce);
                    let Ok(sealed) = nacl_box_seal(br#"{"version":2}"#, &s_nonce, &client_pub, skp.secret_bytes()) else { return };
                    let mut sinfo = Vec::with_capacity(24 + sealed.len());
                    sinfo.extend_from_slice(&s_nonce);
                    sinfo.extend_from_slice(&sealed);
                    if write_derp_frame(&mut tls, FRAME_SERVER_INFO, &sinfo).await.is_err() {
                        return;
                    }
                    let (mut r, mut w) = tokio::io::split(tls);
                    let (tx, mut rx) = mpsc::channel::<(u8, Vec<u8>)>(128);
                    peers.lock().await.insert((mount.clone(), client_pub), tx.clone());
                    let w_cancel = conn_cancel.clone();
                    let w_task = tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = w_cancel.cancelled() => break,
                                msg = rx.recv() => {
                                    let Some((ft, pl)) = msg else { break };
                                    if write_derp_frame(&mut w, ft, &pl).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    loop {
                        let frame = tokio::select! {
                            _ = conn_cancel.cancelled() => break,
                            res = read_derp_frame(&mut r) => match res {
                                Ok(f) => f,
                                Err(_) => break,
                            }
                        };
                        let (ft, pl) = frame;
                        match ft {
                            FRAME_SEND_PACKET if pl.len() >= 32 => {
                                let dst: [u8; 32] = pl[0..32].try_into().unwrap();
                                if let Some(dst_tx) = peers.lock().await.get(&(mount.clone(), dst)).cloned() {
                                    let mut fwd = Vec::with_capacity(pl.len());
                                    fwd.extend_from_slice(&client_pub);
                                    fwd.extend_from_slice(&pl[32..]);
                                    let _ = dst_tx.send((FRAME_RECV_PACKET, fwd)).await;
                                }
                            }
                            FRAME_PING => {
                                let _ = tx.send((FRAME_PONG, pl)).await;
                            }
                            _ => {}
                        }
                    }
                    peers.lock().await.retain(|_, live| !live.same_channel(&tx));
                    w_task.abort();
                });
            }
            // Abort AND await every active TLS connection so shutdown genuinely severs DERP!
            conns.abort_all();
            while conns.join_next().await.is_some() {}
            peers.lock().await.clear();
        });
        (format!("https://127.0.0.1:{port}"), cert_sha256, cancel, srv_handle)
    }

    #[tokio::test(start_paused = true)]
    async fn slow_candidates_are_staggered_and_failures_do_not_delay_the_next() {
        let start = tokio::time::Instant::now();
        let attempts = stream::iter(0..4).map(|i| async move {
            match i {
                0 => std::future::pending().await,
                1 => Err("refused".into()),
                2 => Ok(i),
                _ => panic!("dialed after success"),
            }
        });
        assert_eq!(first_connected(attempts, "empty".into()).await, Ok(2));
        assert_eq!(start.elapsed(), Duration::from_millis(250));
        let failures = stream::iter(["refused", "offline"]).map(|e| std::future::ready(Err::<(), _>(e.to_string())));
        assert_eq!(first_connected(failures, "empty".into()).await, Err("offline".into()));
        assert_eq!(start.elapsed(), Duration::from_millis(250));
    }

    fn test_relay(url: &str, pin: Option<String>) -> DerpServerSpec {
        DerpServerSpec {
            url: url.into(),
            ip_derp: true,
            cert_sha256: pin,
            stun_port: Some(0),
            ..DerpServerSpec::default_public()
        }
    }

    #[tokio::test]
    async fn discovery_expands_in_priority_order_and_keeps_the_first_pin() {
        let domain = "ordered.test";
        let txt = DerpServerSpec { url: format!("txt://{domain}"), ..DerpServerSpec::default_public() };
        let relay = test_relay("https://first.test/A", Some("0".repeat(64)));
        let aliases = parse_derp_txt_records(&[
            "https://FIRST.test:443/A/derp/ https://first.test/a".into(),
        ]);
        txt_discovery_cache().lock().unwrap().insert(domain.into(), (Instant::now(), aliases));
        for servers in [
            vec![relay.clone(), txt.clone(), txt.clone()],
            vec![txt, relay.clone(), test_relay("https://first.test/A/derp", None)],
        ] {
            let resolved = resolve_derp_servers(&servers).await.unwrap();
            assert_eq!(resolved.len(), 2);
            assert_eq!(resolved[0], relay);
            assert_eq!(resolved[1].url, "https://first.test/a");
        }
        txt_discovery_cache().lock().unwrap().remove(domain);
    }

    #[test]
    fn txt_relay_aliases_do_not_crowd_out_other_mounts() {
        let mut records = vec![
            "v=omt-derp1; urls=https://FIRST.test/A; stun=1234".into(),
            "https://first.test:443/A/derp/".into(),
        ];
        records.extend((1..MAX_DERP_SERVERS).map(|n| format!("HTTPS://backup.test/n{n}")));
        let parsed = parse_derp_txt_records(&records);
        assert_eq!(parsed.len(), MAX_DERP_SERVERS);
        assert_eq!(parsed[0].url, "https://FIRST.test/A");
        assert_eq!(parsed[0].stun_port, Some(1234));
        assert_eq!(parsed.last().unwrap().url, format!("HTTPS://backup.test/n{}", MAX_DERP_SERVERS - 1));
    }

    #[tokio::test]
    async fn refreshing_mounts_retires_only_the_withdrawn_listener_before_readding_it() {
        let (url, pin, server_cancel, server) = spawn_in_memory_ip_derp_server().await;
        let spec = |path: &str| test_relay(&format!("{url}/{path}"), Some(pin.clone()));
        let key = DerpKeypair::generate();
        let cancel = tokio_util::sync::CancellationToken::new();
        let (tx, mut incoming) = mpsc::channel(8);
        let permits = Arc::new(tokio::sync::Semaphore::new(8));
        let start = |server, preferred| {
            spawn_single_derp_listener(
                server, key.clone(), preferred, Default::default(), tx.clone(),
                permits.clone(), Arc::new(std::sync::Mutex::new(None)), cancel.child_token(),
            )
        };
        let dial = |path: &str| {
            let endpoint = TailscaleEndpoint {
                node_key: key.node_key_string(),
                derp_servers: vec![spec(path)],
                tailscale_ip: None,
            };
            async move { connect_derp_tunnel(&endpoint).await.unwrap().stream }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut active = HashMap::new();
            let both = [spec("A"), spec("A/derp"), spec("a")];
            refresh_derp_listeners(&mut active, &both, &cancel, start).await;
            assert_eq!(active.len(), 2);
            let old_url = derp_upgrade_url(&both[0].url).unwrap();
            let old_task = active[&old_url].task.abort_handle();
            let _old = dial("A").await;
            let mut removed = incoming.recv().await.unwrap();
            let mut retained = dial("a").await;
            let mut other = incoming.recv().await.unwrap();
            refresh_derp_listeners(&mut active, &[spec("a/derp/")], &cancel, start).await;
            assert_eq!(active.len(), 1);
            assert!(old_task.is_finished());
            refresh_derp_listeners(&mut active, &both, &cancel, start).await;
            let mut replacement = dial("A").await;
            let mut fresh = incoming.recv().await.unwrap();
            assert_eq!(removed.stream.read(&mut [0]).await.unwrap(), 0);
            other.stream.write_u8(1).await.unwrap();
            fresh.stream.write_u8(2).await.unwrap();
            assert_eq!(retained.read_u8().await.unwrap(), 1);
            assert_eq!(replacement.read_u8().await.unwrap(), 2);
            refresh_derp_listeners(&mut active, &[], &cancel, start).await;
            assert!(active.is_empty());
            assert_eq!(fresh.stream.read(&mut [0]).await.unwrap(), 0);
            assert_eq!(other.stream.read(&mut [0]).await.unwrap(), 0);
        }).await.expect("listener refresh interrupted a live mount");
        cancel.cancel();
        server_cancel.cancel();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn listener_cancellation_interrupts_a_stalled_upgrade() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/A", socket.local_addr().unwrap());
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut incoming = spawn_derp_listeners(
            vec![test_relay(&url, None), test_relay(&format!("{url}/derp/"), None)],
            DerpKeypair::generate(),
            cancel.clone(),
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            let (mut stream, _) = socket.accept().await.unwrap();
            assert!(read_test_upgrade(&mut stream).await.starts_with("GET /A/derp HTTP/1.1\r\n"));
            cancel.cancel();
            assert!(incoming.recv().await.is_none());
            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        }).await.expect("a withdrawn listener kept its handshake alive");
    }

    fn registration_endpoint(derp_servers: Vec<DerpServerSpec>) -> TailscaleEndpoint {
        TailscaleEndpoint {
            node_key: DerpKeypair::generate().node_key_string(),
            derp_servers,
            tailscale_ip: None,
        }
    }

    #[tokio::test]
    async fn a_stalled_registration_does_not_block_an_independent_peer_key() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let endpoint = registration_endpoint(
            (1..=2).map(|n| test_relay(&format!("{root}/n{n}/derp"), None)).collect(),
        );
        let keys = std::cell::RefCell::new(Vec::new());
        let setup = |server: &DerpServerSpec, key| {
            keys.borrow_mut().push(key);
            let stalled = server.url.ends_with("/n1/derp");
            async move {
                if stalled { std::future::pending::<()>().await; }
            }
        };
        let (mut first, mut second) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::select! {
                _ = connect_derp_tunnel_with_setup(&endpoint, Default::default(), setup) => {
                    panic!("unexpected end of handshake")
                }
                sockets = async {
                    let (first, _) = listener.accept().await.unwrap();
                    let (mut second, _) = listener.accept().await.unwrap();
                    assert!(read_test_upgrade(&mut second).await.starts_with("GET /n2/derp HTTP/1.1\r\n"));
                    assert_eq!(first.try_read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
                    (first, second)
                } => sockets,
            }
        }).await.expect("registration must overlap TCP without blocking the second node");
        let keys = keys.into_inner();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        tokio::time::timeout(Duration::from_secs(1), async {
            assert_eq!(first.read(&mut [0]).await.unwrap(), 0);
            assert_eq!(second.read(&mut [0]).await.unwrap(), 0);
        }).await.expect("cancelled dial left a relay socket open");
    }

    #[tokio::test]
    async fn registration_outlasting_an_idle_socket_reconnects_without_registering_twice() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/n1", listener.local_addr().unwrap());
        let endpoint = registration_endpoint(vec![test_relay(&url, None)]);
        let registered = tokio::sync::Notify::new();
        let calls = std::cell::Cell::new(0);
        let dial = connect_derp_tunnel_with_setup(&endpoint, Default::default(), |_, _| {
            calls.set(calls.get() + 1);
            registered.notified()
        });
        let server = async {
            let (mut idle, _) = listener.accept().await.unwrap();
            idle.shutdown().await.unwrap();
            assert_eq!(idle.read(&mut [0]).await.unwrap(), 0);
            registered.notify_one();
            let (mut replacement, _) = listener.accept().await.unwrap();
            assert!(read_test_upgrade(&mut replacement).await.starts_with("GET /n1/derp HTTP/1.1\r\n"));
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::select! {
                _ = dial => panic!("lost an otherwise usable relay after idle timeout"),
                _ = server => {},
            }
        }).await.unwrap();
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test]
    async fn registration_and_tls_failure_never_replay_an_upgrade_or_leak_a_token() {
        use futures_util::FutureExt as _;
        let (acceptor, pin) = test_tls_acceptor();
        for (expected_pin, send_token, fail_tls) in [
            (Some(pin), true, false),
            (None, false, false),
            (Some("0".repeat(64)), false, true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let root = format!("https://{}", listener.local_addr().unwrap());
            let endpoint = registration_endpoint(vec![test_relay(&root, expected_pin)]);
            let mut options = DerpTunnelOptions::default();
            options.derp_tokens_by_origin.insert(root, "relay-secret".into());
            let registration = tokio::sync::Notify::new();
            let calls = std::cell::Cell::new(0);
            let dial = connect_derp_tunnel_with_setup(&endpoint, options, |_, _| {
                calls.set(calls.get() + 1);
                async {
                    registration.notified().await;
                    None::<String> // An unavailable registration can still use a token-policy relay.
                }
            });
            let server = async {
                let (tcp, _) = listener.accept().await.unwrap();
                let tls = acceptor.accept(tcp).await;
                if fail_tls {
                    assert!(tls.is_err());
                    return;
                }
                let mut tls = tls.unwrap();
                assert!(tls.read(&mut [0]).now_or_never().is_none());
                registration.notify_one();
                let request = read_test_upgrade(&mut tls).await;
                assert_eq!(request.matches("relay-secret").count(), usize::from(send_token));
                assert!(!request.to_ascii_lowercase().contains("authorization:"));
                tls.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await.unwrap();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(dial, server)
            }).await.expect("TLS failed without cancelling setup, or Upgrade was replayed");
            let error = result.err().unwrap();
            let expected = if fail_tls { "TLS handshake failed" } else { "403 Forbidden" };
            assert!(error.contains(expected), "{error}");
            assert_eq!(calls.get(), 1);
        }
    }

    async fn open_test_tunnel(
        spec: DerpServerSpec,
        p2p_enabled: bool,
    ) -> (DerpTunnel, IncomingDerpStream, tokio_util::sync::CancellationToken) {
        let (viewer, incoming, cancel, _) = open_test_tunnel_with_key(spec, p2p_enabled).await;
        (viewer, incoming, cancel)
    }

    async fn open_test_tunnel_with_key(
        spec: DerpServerSpec,
        p2p_enabled: bool,
    ) -> (
        DerpTunnel,
        IncomingDerpStream,
        tokio_util::sync::CancellationToken,
        DerpKeypair,
    ) {
        let key = DerpKeypair::generate();
        let cancel = tokio_util::sync::CancellationToken::new();
        let options = DerpTunnelOptions { p2p_enabled, ..Default::default() };
        let (ready, started) = oneshot::channel();
        let mut incoming = spawn_derp_listeners_with_options(
            vec![spec.clone()], key.clone(), cancel.clone(), 16, Some(ready), options.clone(),
        );
        let endpoint = TailscaleEndpoint {
            node_key: key.node_key_string(),
            derp_servers: vec![spec],
            tailscale_ip: None,
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            started.await.unwrap();
            let (viewer, device) = tokio::join!(
                connect_derp_tunnel_with_options(&endpoint, options),
                incoming.recv(),
            );
            (viewer.unwrap(), device.unwrap(), cancel, key)
        }).await.expect("DERP connect timed out")
    }

    #[test]
    fn listener_backoff_restarts_only_after_a_healthy_session() {
        let grown = Duration::from_secs(30);
        // The dial never connected: the outage continues.
        assert_eq!(derp_retry_backoff(grown, None), grown);
        // Accepted and dropped at once: still the same incident.
        assert_eq!(derp_retry_backoff(grown, Some(Duration::from_secs(2))), grown);
        assert_eq!(derp_retry_backoff(grown, Some(Duration::from_millis(29_999))), grown);
        // A long-lived session ended (idle timeout, server restart): redial quickly.
        assert_eq!(derp_retry_backoff(grown, Some(Duration::from_secs(30))), Duration::from_secs(1));
        assert_eq!(derp_retry_backoff(grown, Some(Duration::from_secs(3600))), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn relay_fault_reconnect() {
        let (a, pin_a, ca, _a) = spawn_in_memory_ip_derp_server().await;
        let (b, pin_b, cb, _b) = spawn_in_memory_ip_derp_server().await;
        let key = DerpKeypair::generate();
        let stop = tokio_util::sync::CancellationToken::new();
        let options = DerpTunnelOptions {
            p2p_enabled: false,
            ..Default::default()
        };
        let primary = test_relay(&a, Some(pin_a.clone()));
        let backup = test_relay(&b, Some(pin_b));
        let mut incoming = spawn_derp_listeners_with_options(
            vec![primary, backup.clone()],
            key.clone(),
            stop.clone(),
            16,
            None,
            options.clone(),
        );
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let front = format!("https://{}", proxy.local_addr().unwrap());
        let (tx, mut cuts) = mpsc::channel(10);
        tokio::spawn(async move {
            while let Ok((mut down, _)) = proxy.accept().await {
                let mut up = tokio::net::TcpStream::connect(a.trim_start_matches("https://"))
                    .await
                    .unwrap();
                let (cut, mut rx) = oneshot::channel::<()>();
                tx.send(cut).await.unwrap();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = &mut rx => (),
                        _ = tokio::io::copy_bidirectional(&mut down,&mut up) => (),
                    }
                });
            }
        });
        let endpoint = TailscaleEndpoint {
            node_key: key.node_key_string(),
            derp_servers: vec![test_relay(&front, Some(pin_a)), backup],
            tailscale_ip: None,
        };
        tokio::time::sleep(Duration::from_millis(350)).await;
        tokio::time::timeout(Duration::from_secs(15), async {
            for i in 1..=3 {
                let mut viewer = connect_derp_tunnel_with_options(&endpoint, options.clone())
                    .await
                    .unwrap();
                let mut dev = incoming.recv().await.unwrap();
                viewer.stream.write_all(b"probe").await.unwrap();
                let mut buf = [0; 5];
                dev.stream.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"probe");
                dev.stream.write_all(b"reply").await.unwrap();
                viewer.stream.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"reply");
                println!("attempt {i} path {:?}", viewer.path);
                if viewer.path == DerpTunnelPath::DerpRelay(b.clone()) {
                    assert_eq!(i, 3);
                    ca.cancel();
                    cb.cancel();
                    stop.cancel();
                    return;
                }
                cuts.recv().await.unwrap().send(()).unwrap();
                assert_eq!(viewer.stream.read(&mut buf).await.unwrap(), 0);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("repeatedly picked the broken relay");
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ip_derp_self_signed_tls_pin_and_bidirectional_stream_tunnel() {
        let (url, cert_sha256, srv_cancel, srv_handle) = spawn_in_memory_ip_derp_server().await;

        let unpinned = test_relay(&url, None);
        let probe = probe_derp_server(&unpinned).await;
        assert!(probe.ok, "probe failed: {:?}", probe.error);
        assert_eq!(probe.cert_sha256.as_deref(), Some(cert_sha256.as_str()));

        let bad_pin = test_relay(&url, Some("0".repeat(64)));
        assert!(!probe_derp_server(&bad_pin).await.ok);

        let pinned = test_relay(&url, Some(cert_sha256));
        let (mut viewer, server_in, dev_cancel) = open_test_tunnel(pinned, false).await;
        assert_eq!(viewer.path, DerpTunnelPath::DerpRelay(url.clone()));
        assert_eq!(server_in.path, DerpTunnelPath::DerpRelay(url));
        assert!(server_in.p2p_auth_ready.is_none());
        let mut dev_stream = server_in.stream;

        tokio::time::timeout(Duration::from_secs(5), async {
            viewer.stream.write_all(b"hello-via-ip-derp").await.unwrap();
            let mut buf = [0u8; 17];
            dev_stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"hello-via-ip-derp");

            dev_stream.write_all(b"pong-from-omtc").await.unwrap();
            let mut reply = [0u8; 14];
            viewer.stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"pong-from-omtc");
        })
        .await
        .expect("DERP relay exchange timed out");

        dev_cancel.cancel();
        srv_cancel.cancel();
        let _ = srv_handle.await;
    }

    #[tokio::test]
    async fn ip_derp_upgrades_to_direct_p2p_after_auth_and_survives_derp_shutdown() {
        let (url, cert_sha256, srv_cancel, srv_handle) = spawn_in_memory_ip_derp_server().await;
        let spec = test_relay(&url, Some(cert_sha256));
        let (mut viewer, mut server_in, dev_cancel, key) =
            open_test_tunnel_with_key(spec, true).await;
        let target = *key.public_bytes();
        let relay = derp_upgrade_url(&url).unwrap().to_string();
        tunnel::relay_health().record_failure(target, &relay, tokio::time::Instant::now());
        assert_eq!(tunnel::test_relay_failure_count(target, &relay), 1);

        // 1. Before visitor auth, stream MUST be on DERP relay (zero pre-auth P2P!).
        assert!(!viewer.path_rx.borrow().is_direct_p2p());
        assert!(!server_in.path_rx.borrow().is_direct_p2p());

        // Exchange pre-auth handshake traffic over DERP seamlessly.
        tokio::time::timeout(Duration::from_secs(5), async {
            viewer.stream.write_all(b"pre-auth-e2e").await.unwrap();
            let mut b = [0u8; 12];
            server_in.stream.read_exact(&mut b).await.unwrap();
            assert_eq!(&b, b"pre-auth-e2e");
        })
        .await
        .expect("pre-auth exchange timed out");

        // 2. Signal visitor auth completion -> triggers post-auth P2P cutover!
        server_in
            .p2p_auth_ready
            .take()
            .expect("p2p_auth_ready present")
            .send(())
            .unwrap();

        tokio::time::timeout(Duration::from_secs(10), async {
            while !viewer.path_rx.borrow().is_direct_p2p() {
                viewer.path_rx.changed().await.unwrap();
            }
            while !server_in.path_rx.borrow().is_direct_p2p() {
                server_in.path_rx.changed().await.unwrap();
            }
        })
        .await
        .expect("both sides must upgrade to direct P2P after auth");
        assert_eq!(tunnel::test_relay_failure_count(target, &relay), 0);

        // 3. COMPLETELY kill the IP-DERP relay AND await all server TLS tasks exiting!
        srv_cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), srv_handle)
            .await
            .expect("DERP server shutdown timed out")
            .unwrap();

        // 4. Verify live bidirectional traffic continues over pure direct P2P!
        tokio::time::timeout(Duration::from_secs(5), async {
            viewer.stream.write_all(b"direct-p2p-no-derp!").await.unwrap();
            let mut buf = [0u8; 19];
            server_in.stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"direct-p2p-no-derp!");

            server_in.stream.write_all(b"p2p-ack-from-omtc").await.unwrap();
            let mut reply = [0u8; 17];
            viewer.stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"p2p-ack-from-omtc");
        })
        .await
        .expect("post-DERP-shutdown P2P exchange timed out");
        assert_eq!(tunnel::test_relay_failure_count(target, &relay), 0);

        dev_cancel.cancel();
    }

    #[tokio::test]
    async fn ip_derp_p2p_unauthenticated_peer_stays_on_derp_without_upgrade() {
        let (url, cert_sha256, srv_cancel, srv_handle) = spawn_in_memory_ip_derp_server().await;
        let spec = test_relay(&url, Some(cert_sha256));
        let (mut viewer, mut server_in, dev_cancel) = open_test_tunnel(spec, true).await;

        // Drop p2p_auth_ready without sending -> simulates auth never authorizing P2P.
        drop(server_in.p2p_auth_ready.take());
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!viewer.path_rx.borrow().is_direct_p2p());
        assert!(!server_in.path_rx.borrow().is_direct_p2p());

        // DERP stream remains fully functional in both directions!
        tokio::time::timeout(Duration::from_secs(5), async {
            viewer.stream.write_all(b"still-on-derp").await.unwrap();
            let mut buf = [0u8; 13];
            server_in.stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"still-on-derp");
        })
        .await
        .expect("DERP fallback exchange timed out");

        dev_cancel.cancel();
        srv_cancel.cancel();
        let _ = srv_handle.await;
    }

    #[tokio::test]
    async fn ip_derp_p2p_negotiated_but_declined_falls_back_losslessly_to_derp() {
        // Exercises the full p2p2 post-auth signaling exchange where BOTH peers
        // advertise p2p2, Ready/Offer/Answer/Select/SelectAck(false) complete
        // (simulating unreachable candidates / opposite-side timeout), and BOTH
        // sides continue lossless bidirectional I/O on the original DERP stream.
        let (url, cert_sha256, srv_cancel, srv_handle) = spawn_in_memory_ip_derp_server().await;
        let spec = test_relay(&url, Some(cert_sha256));
        let device_kp = DerpKeypair::generate();
        let dev_conn = connect_derp_client(&spec, &device_kp, true, None).await.unwrap();
        let (mut dev_r, mut dev_w) = tokio::io::split(dev_conn.io);

        let endpoint = TailscaleEndpoint {
            node_key: device_kp.node_key_string(),
            derp_servers: vec![spec],
            tailscale_ip: None,
        };
        let connect_fut = connect_derp_tunnel(&endpoint);

        // Device side manually drives p2p2 OPEN_ACK -> Ready -> Offer -> Answer(None) -> Select(false) -> SelectAck(false) -> DATA!
        let dev_task = tokio::spawn(async move {
            let (peer_key, stream_id) = loop {
                let (ft, pl) = tokio::time::timeout(Duration::from_secs(5), read_derp_frame(&mut dev_r))
                    .await
                    .unwrap()
                    .unwrap();
                if ft == FRAME_RECV_PACKET && pl.len() >= 32 + OMTD_HEADER_LEN {
                    let pk: [u8; 32] = pl[0..32].try_into().unwrap();
                    if let Some((OMTD_KIND_OPEN, sid, _, body)) = decode_omtd_packet(&pl[32..]) {
                        assert_eq!(body, OMTD_OPEN_CAP_P2P);
                        break (pk, sid);
                    }
                }
            };
            let nonce = [0x77u8; P2P_NONCE_LEN];
            let ack = encode_send_packet(
                &peer_key,
                &encode_omtd_packet(OMTD_KIND_OPEN_ACK, stream_id, 0, &encode_open_ack_p2p_body(nonce)),
            );
            write_derp_frame(&mut dev_w, FRAME_SEND_PACKET, &ack).await.unwrap();

            // Send Ready right away (simulating post-auth).
            let ready = seal_p2p_signal(&device_kp, &peer_key, stream_id, P2P_ROLE_ANSWERING, nonce, DerpP2pSignal::Ready).unwrap();
            let pkt = encode_send_packet(&peer_key, &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 0, &ready));
            write_derp_frame(&mut dev_w, FRAME_SEND_PACKET, &pkt).await.unwrap();

            let mut received_data = Vec::new();
            let mut next_data_seq = 1u32;

            // Wait for client's Offer (preserving any concurrent DATA), reply Answer(None).
            loop {
                let (ft, pl) = tokio::time::timeout(Duration::from_secs(6), read_derp_frame(&mut dev_r))
                    .await
                    .unwrap()
                    .unwrap();
                if ft == FRAME_RECV_PACKET && pl.len() >= 32 + OMTD_HEADER_LEN {
                    if let Some((kind, sid, seq, body)) = decode_omtd_packet(&pl[32..]) {
                        if sid == stream_id {
                            if kind == OMTD_KIND_DATA {
                                assert_eq!(seq, next_data_seq);
                                next_data_seq += 1;
                                received_data.extend_from_slice(body);
                            } else if kind == OMTD_KIND_P2P_SIGNAL {
                                if let Ok(DerpP2pSignal::Offer(_)) = open_p2p_signal(&device_kp, &peer_key, stream_id, P2P_ROLE_CONTROLLING, nonce, body) {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let ans = seal_p2p_signal(&device_kp, &peer_key, stream_id, P2P_ROLE_ANSWERING, nonce, DerpP2pSignal::Answer(None)).unwrap();
            let pkt = encode_send_packet(&peer_key, &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 2, &ans));
            write_derp_frame(&mut dev_w, FRAME_SEND_PACKET, &pkt).await.unwrap();

            // Expect Select { direct: false }, reply SelectAck { direct: false }.
            loop {
                let (ft, pl) = tokio::time::timeout(Duration::from_secs(6), read_derp_frame(&mut dev_r))
                    .await
                    .unwrap()
                    .unwrap();
                if ft == FRAME_RECV_PACKET && pl.len() >= 32 + OMTD_HEADER_LEN {
                    if let Some((kind, sid, seq, body)) = decode_omtd_packet(&pl[32..]) {
                        if sid == stream_id {
                            if kind == OMTD_KIND_DATA {
                                assert_eq!(seq, next_data_seq);
                                next_data_seq += 1;
                                received_data.extend_from_slice(body);
                            } else if kind == OMTD_KIND_P2P_SIGNAL {
                                if let Ok(DerpP2pSignal::Select { direct }) = open_p2p_signal(&device_kp, &peer_key, stream_id, P2P_ROLE_CONTROLLING, nonce, body) {
                                    assert!(!direct, "client must select DERP fallback when Answer is None");
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let sack = seal_p2p_signal(&device_kp, &peer_key, stream_id, P2P_ROLE_ANSWERING, nonce, DerpP2pSignal::SelectAck { direct: false }).unwrap();
            let pkt = encode_send_packet(&peer_key, &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 4, &sack));
            write_derp_frame(&mut dev_w, FRAME_SEND_PACKET, &pkt).await.unwrap();

            // Send reply proving DERP stays live after SelectAck(false), then verify
            // both pre-fallback and post-fallback DATA arrive in exact order.
            let reply = encode_send_packet(&peer_key, &encode_omtd_packet(OMTD_KIND_DATA, stream_id, 1, b"derp-still-alive"));
            write_derp_frame(&mut dev_w, FRAME_SEND_PACKET, &reply).await.unwrap();

            let expected = b"during-negotiation:after-p2p-fallback";
            while received_data.len() < expected.len() {
                let (ft, pl) = tokio::time::timeout(Duration::from_secs(5), read_derp_frame(&mut dev_r))
                    .await
                    .unwrap()
                    .unwrap();
                if ft == FRAME_RECV_PACKET && pl.len() >= 32 + OMTD_HEADER_LEN {
                    if let Some((OMTD_KIND_DATA, sid, seq, body)) = decode_omtd_packet(&pl[32..]) {
                        if sid == stream_id {
                            assert_eq!(seq, next_data_seq);
                            next_data_seq += 1;
                            received_data.extend_from_slice(body);
                        }
                    }
                }
            }
            assert_eq!(received_data.as_slice(), expected);
        });

        let mut viewer = tokio::time::timeout(Duration::from_secs(10), connect_fut)
            .await
            .expect("connect timed out")
            .unwrap();

        tokio::time::timeout(Duration::from_secs(10), async {
            viewer.stream.write_all(b"during-negotiation:").await.unwrap();
            let mut reply = [0u8; 16];
            viewer.stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"derp-still-alive");
            viewer.stream.write_all(b"after-p2p-fallback").await.unwrap();
        })
        .await
        .expect("DERP fallback exchange timed out");
        assert!(!viewer.path_rx.borrow().is_direct_p2p());

        dev_task.await.unwrap();
        srv_cancel.cancel();
        let _ = srv_handle.await;
    }

    #[test]
    fn parse_derp_txt_records_expands_structured_and_plain_urls_safely() {
        let records = vec![
            "v=omt-derp1; urls=https://public.ohmyterm.cn,https://public-us.ohmyterm.cn; stun=3478".to_string(),
            "https://backup.example.com/derp http://insecure.example.com txt://loop.example.com".to_string(),
        ];
        let parsed = parse_derp_txt_records(&records);
        let urls: Vec<&str> = parsed.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://public.ohmyterm.cn",
                "https://public-us.ohmyterm.cn",
                "https://backup.example.com/derp",
            ]
        );
        assert_eq!(parsed[0].stun_port, Some(3478));
        assert_eq!(parsed[1].stun_port, Some(3478));
        assert_eq!(parsed[2].stun_port, None);
    }

    #[test]
    fn dns_txt_query_and_response_codec_roundtrip() {
        let query = encode_dns_txt_query("stun.ohmyterm.com", 0x4242).unwrap();
        assert_eq!(&query[0..2], &[0x42, 0x42]);
        // Craft a minimal valid DNS TXT response with compressed owner name pointer (0xC0 0x0C)
        let mut resp = query.clone();
        resp[2] = 0x81; // QR=1, RD=1
        resp[3] = 0x80; // RA=1, RCODE=0
        resp[7] = 0x01; // ANCOUNT=1
        let txt_val = b"v=omt-derp1; urls=https://public.ohmyterm.cn";
        resp.extend_from_slice(&[0xC0, 0x0C]); // pointer to question name
        resp.extend_from_slice(&16u16.to_be_bytes()); // TYPE=TXT
        resp.extend_from_slice(&1u16.to_be_bytes()); // CLASS=IN
        resp.extend_from_slice(&300u32.to_be_bytes()); // TTL
        resp.extend_from_slice(&((txt_val.len() + 1) as u16).to_be_bytes()); // RDLENGTH
        resp.push(txt_val.len() as u8);
        resp.extend_from_slice(txt_val);
        let decoded = decode_dns_txt_response(&resp, 0x4242, "stun.ohmyterm.com").unwrap();
        assert_eq!(decoded, vec![String::from_utf8(txt_val.to_vec()).unwrap()]);
        // Mismatched domain must be rejected!
        assert!(decode_dns_txt_response(&resp, 0x4242, "other.example.com").is_err());
    }

    #[tokio::test]
    async fn short_abnormal_relay_disconnect_is_recorded_for_that_target_only() {
        let (url, cert_sha256, srv_cancel, srv_handle) = spawn_in_memory_ip_derp_server().await;
        let spec = test_relay(&url, Some(cert_sha256));
        let (viewer, _server_in, dev_cancel, key) =
            open_test_tunnel_with_key(spec.clone(), false).await;
        let target = *key.public_bytes();
        let relay = derp_upgrade_url(&spec.url).unwrap().to_string();
        assert_eq!(tunnel::test_relay_failure_count(target, &relay), 0);

        // Sever the relay connection without a peer CLOSE: this is a short abnormal failure.
        srv_cancel.cancel();
        let _ = srv_handle.await;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if tunnel::test_relay_failure_count(target, &relay) > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("short abnormal relay disconnect was not recorded");
        assert_eq!(tunnel::test_relay_failure_count([0xAB; 32], &relay), 0);

        dev_cancel.cancel();
        drop(viewer);
    }

    #[tokio::test]
    async fn normal_close_does_not_mark_relay_failed() {
        let (url, cert_sha256, srv_cancel, srv_handle) = spawn_in_memory_ip_derp_server().await;
        let spec = test_relay(&url, Some(cert_sha256));
        let (mut viewer, server_in, dev_cancel, key) =
            open_test_tunnel_with_key(spec.clone(), false).await;
        let target = *key.public_bytes();
        let relay = derp_upgrade_url(&spec.url).unwrap().to_string();

        // Dropping the device stream sends a normal OMTD_CLOSE to the viewer.
        drop(server_in);
        let mut buf = [0u8; 8];
        assert_eq!(tokio::time::timeout(Duration::from_secs(3), viewer.stream.read(&mut buf)).await.unwrap().unwrap(), 0);
        assert_eq!(tunnel::test_relay_failure_count(target, &relay), 0);

        dev_cancel.cancel();
        srv_cancel.cancel();
        let _ = srv_handle.await;
    }

    #[tokio::test]
    async fn cooled_relay_is_still_used_when_backup_relay_fails() {
        let (url_a, cert_sha256_a, srv_cancel_a, srv_handle_a) =
            spawn_in_memory_ip_derp_server().await;
        let spec_a = test_relay(&url_a, Some(cert_sha256_a));
        let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead.local_addr().unwrap();
        drop(dead);
        let spec_b = test_relay(&format!("https://{dead_addr}"), Some("0".repeat(64)));

        let key = DerpKeypair::generate();
        let cancel = tokio_util::sync::CancellationToken::new();
        let options = DerpTunnelOptions { p2p_enabled: false, ..Default::default() };
        let (ready, started) = oneshot::channel();
        let mut incoming = spawn_derp_listeners_with_options(
            vec![spec_a.clone()],
            key.clone(),
            cancel.clone(),
            16,
            Some(ready),
            options.clone(),
        );
        let target = *key.public_bytes();
        let relay_a = derp_upgrade_url(&spec_a.url).unwrap().to_string();
        let now = tokio::time::Instant::now();
        tunnel::relay_health().record_failure(target, &relay_a, now);
        tunnel::relay_health().record_failure(target, &relay_a, now);
        assert!(tunnel::relay_health().is_cooling(target, &relay_a, now));

        let endpoint = TailscaleEndpoint {
            node_key: key.node_key_string(),
            derp_servers: vec![spec_a.clone(), spec_b],
            tailscale_ip: None,
        };
        let (viewer, device) = tokio::time::timeout(Duration::from_secs(10), async {
            started.await.unwrap();
            let (viewer, device) = tokio::join!(
                connect_derp_tunnel_with_options(&endpoint, options),
                incoming.recv(),
            );
            (viewer.unwrap(), device.unwrap())
        })
        .await
        .expect("fallback to cooling relay timed out");
        assert_eq!(viewer.path, DerpTunnelPath::DerpRelay(spec_a.url.clone()));
        assert_eq!(device.path, DerpTunnelPath::DerpRelay(spec_a.url.clone()));

        drop((viewer, device));
        cancel.cancel();
        srv_cancel_a.cancel();
        let _ = srv_handle_a.await;
    }

    #[tokio::test]
    async fn losing_race_candidate_is_not_marked_failed() {
        let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_addr = stalled.local_addr().unwrap();
        let stalled_task = tokio::spawn(async move {
            let mut sockets = Vec::new();
            loop {
                match stalled.accept().await {
                    Ok((socket, _)) => sockets.push(socket),
                    Err(_) => break,
                }
            }
        });
        let spec_stalled = test_relay(&format!("https://{stalled_addr}"), Some("0".repeat(64)));

        let (url_b, cert_sha256_b, srv_cancel_b, srv_handle_b) =
            spawn_in_memory_ip_derp_server().await;
        let spec_b = test_relay(&url_b, Some(cert_sha256_b));
        let key = DerpKeypair::generate();
        let cancel = tokio_util::sync::CancellationToken::new();
        let options = DerpTunnelOptions { p2p_enabled: false, ..Default::default() };
        let (ready, started) = oneshot::channel();
        let mut incoming = spawn_derp_listeners_with_options(
            vec![spec_b.clone()],
            key.clone(),
            cancel.clone(),
            16,
            Some(ready),
            options.clone(),
        );
        let target = *key.public_bytes();
        let stalled_key = derp_upgrade_url(&spec_stalled.url).unwrap().to_string();
        let endpoint = TailscaleEndpoint {
            node_key: key.node_key_string(),
            derp_servers: vec![spec_stalled, spec_b.clone()],
            tailscale_ip: None,
        };
        let (viewer, device) = tokio::time::timeout(Duration::from_secs(10), async {
            started.await.unwrap();
            let (viewer, device) = tokio::join!(
                connect_derp_tunnel_with_options(&endpoint, options),
                incoming.recv(),
            );
            (viewer.unwrap(), device.unwrap())
        })
        .await
        .expect("connect with stalled race candidate timed out");
        assert_eq!(viewer.path, DerpTunnelPath::DerpRelay(spec_b.url.clone()));
        assert_eq!(tunnel::test_relay_failure_count(target, &stalled_key), 0);

        drop((viewer, device));
        cancel.cancel();
        srv_cancel_b.cancel();
        let _ = srv_handle_b.await;
        stalled_task.abort();
    }
}
