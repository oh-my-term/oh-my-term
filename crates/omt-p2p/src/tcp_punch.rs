//! Authenticated, AEAD-encrypted Direct-TCP transport with TCP Simultaneous
//! Open (hole punching) for NAT traversal and cellular UDP-QoS bypass.
//!
//! Why this exists alongside WebRTC UDP (`str0m`):
//! - China Telecom 5G/4G cellular aggressively polices sustained UDP flows
//!   (25–39% loss, 1.6s+ queueing delay) while leaving TCP unthrottled.
//! - Dual-stack peers on China Telecom 5G / home broadband receive globally
//!   routable IPv6 addresses with stateful firewalls (no NAT) where TCP
//!   simultaneous open succeeds with ~zero external infrastructure.
//! - On LAN, VPN mesh, public IP, and EIM IPv4 NATs (with TCP STUN), Direct
//!   TCP delivers native 2 MiB framing with zero SCTP fragmentation and
//!   sub-50ms RST death detection.
//!
//! Security model:
//! - Mutual authentication keys are derived via HKDF-SHA256 from both peers'
//!   `SignalBlob` credentials (which traveled inside E2E-encrypted
//!   `TYPE_P2P_SIGNAL`, invisible to `omts`).
//! - 1-RTT mutual HMAC-SHA256 handshake with fresh 16-byte nonces prevents
//!   replay, reflection, and stray port-scanner injection.
//! - Per-connection ChaCha20-Poly1305 AEAD encrypts every data frame and
//!   heartbeat record with monotonic counter nonces.
//! - Deterministic tie-breaking: the `Controlling` (viewer) side picks the
//!   single winning stream and signals `ACCEPT` vs `REJECT` inside the
//!   authenticated `Confirm` message so both peers lock onto the exact same
//!   TCP connection even when passive accept and active connect race.

use crate::transport::{P2pError, PathEvent, Role};
use crate::frag::MAX_FRAME;
use crate::net_probe::HostDiscovery;
use crate::path_probe::{PathProbe, ProbeObserver};
use crate::signal::{self, SignalBlob, TcpCandidateKind};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::{hkdf, hmac};
use socket2::{Domain, Protocol, Socket, TcpKeepalive, Type};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};

const HANDSHAKE_MAGIC: [u8; 4] = *b"OMTP";
const HANDSHAKE_VER: u8 = 1;
const ROLE_CONTROLLING: u8 = 1;
const ROLE_ANSWERING: u8 = 2;
const DECISION_REJECT: u8 = 0;
const DECISION_ACCEPT: u8 = 1;

const HELLO_LEN: usize = 4 + 1 + 1 + 16 + 32; // 54 bytes
const CONFIRM_LEN: usize = 1 + 32; // 33 bytes

const REC_FRAME: u8 = 0x01;
const REC_PING: u8 = 0x02;
const REC_PONG: u8 = 0x03;
const REC_CLOSE: u8 = 0x04;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
const DIAL_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(3);
/// Absolute upper bound on one Direct-TCP punch race (passive + active).
const TCP_PUNCH_DEADLINE: Duration = Duration::from_secs(6);
/// Once all active dialers have finished, keep passive listeners open briefly
/// for late peer SYNs, then conclude TCP punch so UDP can promote promptly.
const TCP_PASSIVE_TAIL: Duration = Duration::from_millis(1200);
const MAX_ACCEPTED_CONNS: usize = 16;

/// Keepalive & death-detection cadence on an established Direct-TCP stream.
const TCP_PING_ACTIVE: Duration = Duration::from_secs(3);
const TCP_PING_IDLE: Duration = Duration::from_secs(10);
const TCP_IDLE_THRESHOLD: Duration = Duration::from_secs(15);
const TCP_PING_TIMEOUT: Duration = Duration::from_secs(5);
/// Routine probe timeout while bulk traffic (e.g. large file downloads) is
/// actively flowing and may queue a ping behind megabytes of in-flight data.
const TCP_PING_TIMEOUT_ACTIVE: Duration = Duration::from_secs(15);
const TCP_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const TCP_CLOSE_WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const TCP_RX_CAP: usize = 8 * 1024 * 1024;

/// Local TCP listeners bound with `SO_REUSEADDR` + `SO_REUSEPORT` on Unix so
/// outbound simultaneous-open dialers share the exact same local ports. On
/// Windows, `SO_REUSEADDR` is avoided (indeterminate Winsock delivery) and
/// `reusable` is false — passive listen + ephemeral direct connect still work.
pub(crate) struct TcpListenerSet {
    v4: Option<(TcpListener, u16, bool)>,
    v6: Option<(TcpListener, u16, bool)>,
}

impl TcpListenerSet {
    /// Bind IPv4 + best-effort IPv6 listeners on ephemeral ports.
    pub(crate) fn bind() -> Self {
        let v4 = bind_reusable_listener(false)
            .ok()
            .and_then(|(l, reusable)| l.local_addr().ok().map(|a| (l, a.port(), reusable)));
        let v6 = bind_reusable_listener(true)
            .ok()
            .and_then(|(l, reusable)| l.local_addr().ok().map(|a| (l, a.port(), reusable)));
        Self { v4, v6 }
    }

    #[cfg(test)]
    pub(crate) fn v4_port(&self) -> Option<u16> {
        self.v4.as_ref().map(|(_, p, _)| *p)
    }

    /// Returns the IPv4 listener port ONLY when shared-port socket reuse was
    /// genuinely established (Unix `SO_REUSEADDR` + `SO_REUSEPORT`), so callers
    /// never run shared-port TCP STUN on platforms without safe port sharing.
    pub(crate) fn v4_reusable_port(&self) -> Option<u16> {
        self.v4
            .as_ref()
            .and_then(|(_, p, reusable)| reusable.then_some(*p))
    }

    /// Assemble local `SignalBlob::tcp_candidates` (capped at 8):
    /// 1. Global unicast IPv6 host candidates (zero-NAT direct path on cellular/broadband)
    /// 2. Usable IPv4 host candidates (LAN / mesh / public)
    /// 3. IPv4 TCP srflx candidate (for NATed IPv4 simultaneous open)
    /// 4. Loopback fallback if no non-loopback host exists (local/unit tests)
    pub(crate) fn build_candidates(
        &self,
        discovery: &HostDiscovery,
        tcp_srflx_v4: Option<SocketAddr>,
    ) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen: HashSet<SocketAddr> = HashSet::new();
        {
            let mut push = |kind: TcpCandidateKind, addr: SocketAddr| {
                if out.len() < 8 && seen.insert(addr) {
                    out.push(signal::format_tcp_candidate(kind, addr));
                }
            };

            if let Some((_, v6_port, _)) = &self.v6 {
                for &ip6 in &discovery.host_v6 {
                    push(TcpCandidateKind::Host, SocketAddr::new(IpAddr::V6(ip6), *v6_port));
                }
            }
            if let Some((_, v4_port, _)) = &self.v4 {
                for &ip4 in &discovery.host_v4 {
                    push(TcpCandidateKind::Host, SocketAddr::new(IpAddr::V4(ip4), *v4_port));
                }
                if let Some(srflx) = tcp_srflx_v4 {
                    push(TcpCandidateKind::Srflx, srflx);
                }
            }
        }
        if out.is_empty() {
            if let Some((_, v4_port, _)) = &self.v4 {
                // Loopback-only / offline test host: still advertise primary_v4
                // so loopback tests exercise the real Direct-TCP path.
                out.push(signal::format_tcp_candidate(
                    TcpCandidateKind::Host,
                    SocketAddr::new(IpAddr::V4(discovery.primary_v4), *v4_port),
                ));
            }
        }
        out
    }
}

fn bind_reusable_listener(ipv6: bool) -> std::io::Result<(TcpListener, bool)> {
    let domain = if ipv6 { Domain::IPV6 } else { Domain::IPV4 };
    let sock = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    #[cfg(unix)]
    let reusable = sock.set_reuse_address(true).is_ok() && sock.set_reuse_port(true).is_ok();
    #[cfg(not(unix))]
    let reusable = false;
    if ipv6 {
        // Never discard IPV6_V6ONLY errors: we must know the family semantics.
        sock.set_only_v6(true)?;
    }
    sock.set_nonblocking(true)?;
    let bind_addr: SocketAddr = if ipv6 {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };
    sock.bind(&bind_addr.into())?;
    sock.listen(32)?;
    let std_listener: std::net::TcpListener = sock.into();
    Ok((TcpListener::from_std(std_listener)?, reusable))
}

fn tune_stream(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let sock = socket2::SockRef::from(stream);
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5));
    let _ = sock.set_tcp_keepalive(&keepalive);
}

/// Authenticated, encrypted Direct-TCP connection ready for data transfer.
pub(crate) struct EstablishedTcp {
    pub(crate) stream: TcpStream,
    pub(crate) tx_key: LessSafeKey,
    pub(crate) rx_key: LessSafeKey,
    pub(crate) peer_addr: SocketAddr,
}

#[derive(Clone)]
struct SessionKeys {
    auth_c2a: [u8; 32],
    auth_a2c: [u8; 32],
    master: [u8; 32],
}

struct KeyLen(usize);
impl hkdf::KeyType for KeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive_session_keys(role: Role, local: &SignalBlob, remote: &SignalBlob) -> SessionKeys {
    let (ctrl, answ) = match role {
        Role::Controlling => (local, remote),
        Role::Answering => (remote, local),
    };
    let mut ikm = Vec::with_capacity(256);
    for part in [
        ctrl.ufrag.as_bytes(),
        ctrl.pwd.as_bytes(),
        ctrl.fingerprint.as_bytes(),
        answ.ufrag.as_bytes(),
        answ.pwd.as_bytes(),
        answ.fingerprint.as_bytes(),
    ] {
        ikm.extend_from_slice(part);
        ikm.push(0x00);
    }
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"omt-p2p-tcp-v1");
    let prk = salt.extract(&ikm);

    let mut out = [0u8; 96];
    prk.expand(&[b"auth-and-master"], KeyLen(96))
        .expect("hkdf expand 96 bytes")
        .fill(&mut out)
        .expect("hkdf fill");

    let mut auth_c2a = [0u8; 32];
    let mut auth_a2c = [0u8; 32];
    let mut master = [0u8; 32];
    auth_c2a.copy_from_slice(&out[0..32]);
    auth_a2c.copy_from_slice(&out[32..64]);
    master.copy_from_slice(&out[64..96]);
    SessionKeys {
        auth_c2a,
        auth_a2c,
        master,
    }
}

fn derive_aead_keys(
    master: &[u8; 32],
    role: Role,
    nonce_c: &[u8; 16],
    nonce_a: &[u8; 16],
) -> (LessSafeKey, LessSafeKey) {
    let mut salt_bytes = [0u8; 32];
    salt_bytes[0..16].copy_from_slice(nonce_c);
    salt_bytes[16..32].copy_from_slice(nonce_a);
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt_bytes);
    let prk = salt.extract(master);

    let mut raw = [0u8; 64];
    prk.expand(&[b"omt-p2p-tcp-aead-v1"], KeyLen(64))
        .expect("hkdf expand 64")
        .fill(&mut raw)
        .expect("hkdf fill");

    let k_c2a = LessSafeKey::new(
        UnboundKey::new(&CHACHA20_POLY1305, &raw[0..32]).expect("chacha20 key"),
    );
    let k_a2c = LessSafeKey::new(
        UnboundKey::new(&CHACHA20_POLY1305, &raw[32..64]).expect("chacha20 key"),
    );
    match role {
        Role::Controlling => (k_c2a, k_a2c),
        Role::Answering => (k_a2c, k_c2a),
    }
}

fn hmac_tag(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&k);
    for p in parts {
        ctx.update(p);
    }
    let sig = ctx.sign();
    let mut out = [0u8; 32];
    out.copy_from_slice(sig.as_ref());
    out
}

fn verify_hmac(key: &[u8; 32], parts: &[&[u8]], expected_tag: &[u8]) -> bool {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut msg = Vec::new();
    for p in parts {
        msg.extend_from_slice(p);
    }
    hmac::verify(&k, &msg, expected_tag).is_ok()
}

async fn run_handshake(
    mut stream: TcpStream,
    role: Role,
    keys: &SessionKeys,
    transport_decided: &AtomicBool,
) -> Option<EstablishedTcp> {
    tune_stream(&stream);
    let peer_addr = stream.peer_addr().ok()?;
    let (my_role, peer_role, my_auth, peer_auth) = match role {
        Role::Controlling => (
            ROLE_CONTROLLING,
            ROLE_ANSWERING,
            &keys.auth_c2a,
            &keys.auth_a2c,
        ),
        Role::Answering => (
            ROLE_ANSWERING,
            ROLE_CONTROLLING,
            &keys.auth_a2c,
            &keys.auth_c2a,
        ),
    };

    let my_nonce: [u8; 16] = rand::random();
    let my_hello_tag = hmac_tag(my_auth, &[b"hello", &[my_role], &my_nonce]);
    let mut hello_out = [0u8; HELLO_LEN];
    hello_out[0..4].copy_from_slice(&HANDSHAKE_MAGIC);
    hello_out[4] = HANDSHAKE_VER;
    hello_out[5] = my_role;
    hello_out[6..22].copy_from_slice(&my_nonce);
    hello_out[22..54].copy_from_slice(&my_hello_tag);

    let mut hello_in = [0u8; HELLO_LEN];
    // Send our Hello immediately and read peer's Hello concurrently (0.5 RTT).
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        stream.write_all(&hello_out).await?;
        stream.read_exact(&mut hello_in).await
    })
    .await
    .ok()?
    .ok()?;

    if hello_in[0..4] != HANDSHAKE_MAGIC
        || hello_in[4] != HANDSHAKE_VER
        || hello_in[5] != peer_role
    {
        return None;
    }
    let mut peer_nonce = [0u8; 16];
    peer_nonce.copy_from_slice(&hello_in[6..22]);
    if !verify_hmac(peer_auth, &[b"hello", &[peer_role], &peer_nonce], &hello_in[22..54]) {
        return None;
    }

    let (nonce_c, nonce_a) = match role {
        Role::Controlling => (&my_nonce, &peer_nonce),
        Role::Answering => (&peer_nonce, &my_nonce),
    };

    // Confirm phase:
    // - Answering speaks FIRST (proving full mutual authentication over both
    //   fresh nonces BEFORE Controlling ever touches `transport_decided`, so a
    //   stale/dead/replayed Hello can NEVER burn the winner slot or reject
    //   viable sibling candidates).
    // - Controlling verifies Answering's Confirm, then atomically claims
    //   `transport_decided` (shared with the UDP grace promoter, making
    //   TCP-vs-UDP split-brain impossible!) and replies ACCEPT or REJECT.
    match role {
        Role::Answering => {
            let tag = hmac_tag(my_auth, &[b"confirm", &[DECISION_ACCEPT], nonce_c, nonce_a]);
            let mut confirm_out = [0u8; CONFIRM_LEN];
            confirm_out[0] = DECISION_ACCEPT;
            confirm_out[1..33].copy_from_slice(&tag);
            tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.write_all(&confirm_out))
                .await
                .ok()?
                .ok()?;

            let mut confirm_in = [0u8; CONFIRM_LEN];
            tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read_exact(&mut confirm_in))
                .await
                .ok()?
                .ok()?;
            let decision = confirm_in[0];
            if !verify_hmac(
                peer_auth,
                &[b"confirm", &[decision], nonce_c, nonce_a],
                &confirm_in[1..33],
            ) {
                return None;
            }
            if decision != DECISION_ACCEPT {
                return None;
            }
            if transport_decided
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return None;
            }
        }
        Role::Controlling => {
            let mut confirm_in = [0u8; CONFIRM_LEN];
            tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read_exact(&mut confirm_in))
                .await
                .ok()?
                .ok()?;
            if confirm_in[0] != DECISION_ACCEPT
                || !verify_hmac(
                    peer_auth,
                    &[b"confirm", &[DECISION_ACCEPT], nonce_c, nonce_a],
                    &confirm_in[1..33],
                )
            {
                return None;
            }

            // Full mutual authentication succeeded! Atomically claim the single
            // transport decision shared with UDP promotion.
            let accepted = transport_decided
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
            let decision = if accepted {
                DECISION_ACCEPT
            } else {
                DECISION_REJECT
            };
            let tag = hmac_tag(my_auth, &[b"confirm", &[decision], nonce_c, nonce_a]);
            let mut confirm_out = [0u8; CONFIRM_LEN];
            confirm_out[0] = decision;
            confirm_out[1..33].copy_from_slice(&tag);
            let sent = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.write_all(&confirm_out))
                .await
                .is_ok_and(|r| r.is_ok());
            if !accepted || !sent {
                // Note: if `accepted && !sent`, do NOT release `transport_decided`
                // because the kernel may have transmitted `DECISION_ACCEPT`
                // before the write error — keeping it set guarantees we never
                // commit UDP while the peer might have committed TCP.
                return None;
            }
        }
    }

    let (tx_key, rx_key) = derive_aead_keys(&keys.master, role, nonce_c, nonce_a);
    Some(EstablishedTcp {
        stream,
        tx_key,
        rx_key,
        peer_addr,
    })
}

async fn dial_once(target: SocketAddr, local_port: Option<u16>) -> std::io::Result<TcpStream> {
    let make_sock = |bind_port: Option<u16>| -> std::io::Result<TcpSocket> {
        let sock = if target.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        if let Some(port) = bind_port {
            #[cfg(unix)]
            {
                sock.set_reuseaddr(true)?;
                sock.set_reuseport(true)?;
                let bind_addr = if target.is_ipv4() {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
                } else {
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port)
                };
                sock.bind(bind_addr)?;
            }
            #[cfg(not(unix))]
            {
                let _ = port;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "shared-port TCP simultaneous open unsupported on this OS",
                ));
            }
        }
        Ok(sock)
    };

    // Try simultaneous-open bind first (Unix reusable listener); if the OS
    // refuses local-port reuse, fall back to an ephemeral source port (still
    // works against passive LAN / IPv6 / public-IP listeners).
    let sock = match make_sock(local_port) {
        Ok(s) => s,
        Err(_) if local_port.is_some() => make_sock(None)?,
        Err(e) => return Err(e),
    };
    tokio::time::timeout(DIAL_ATTEMPT_TIMEOUT, sock.connect(target))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "tcp dial timeout"))?
}

struct SharedAbortGuard(Arc<Mutex<Vec<tokio::task::AbortHandle>>>);

impl SharedAbortGuard {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    fn handle(&self) -> Arc<Mutex<Vec<tokio::task::AbortHandle>>> {
        self.0.clone()
    }

    fn push(&self, h: tokio::task::AbortHandle) {
        if let Ok(mut list) = self.0.lock() {
            list.push(h);
        }
    }
}

impl Drop for SharedAbortGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = self.0.lock() {
            for h in list.drain(..) {
                h.abort();
            }
        }
    }
}

/// Race passive accept + staggered simultaneous-open active dials across all
/// remote TCP candidates. Returns the single mutually-authenticated winning
/// `EstablishedTcp` stream, or `None` when every attempt fails or the punch
/// deadline elapses.
///
/// Dropping this future aborts ALL background dialer, listener, and accepted
/// per-connection handshake tasks cleanly (zero task/socket leaks).
pub(crate) async fn punch_and_connect(
    listeners: TcpListenerSet,
    role: Role,
    local_blob: SignalBlob,
    remote_blob: SignalBlob,
    transport_decided: Arc<AtomicBool>,
) -> Option<EstablishedTcp> {
    let remote_cands = signal::blob_tcp_candidates(&remote_blob).ok()?;
    if remote_cands.is_empty() {
        return None;
    }

    let keys = Arc::new(derive_session_keys(role, &local_blob, &remote_blob));
    let (win_tx, mut win_rx) = mpsc::channel::<EstablishedTcp>(2);
    let guard = SharedAbortGuard::new();

    let v4_port = listeners
        .v4
        .as_ref()
        .and_then(|(_, p, reusable)| reusable.then_some(*p));
    let v6_port = listeners
        .v6
        .as_ref()
        .and_then(|(_, p, reusable)| reusable.then_some(*p));

    // 1. Passive listener arms (IPv4 + IPv6). Accepted handshake subtasks are
    //    tracked inside `guard` so cancelling the punch aborts them too.
    for (listener, _, _) in [listeners.v4, listeners.v6].into_iter().flatten() {
        let keys = keys.clone();
        let decided = transport_decided.clone();
        let tx = win_tx.clone();
        let child_aborts = guard.handle();
        let h = tokio::spawn(async move {
            let mut accepted = 0usize;
            while accepted < MAX_ACCEPTED_CONNS {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                accepted += 1;
                let keys = keys.clone();
                let decided = decided.clone();
                let tx = tx.clone();
                let child = tokio::spawn(async move {
                    if let Some(est) = run_handshake(stream, role, &keys, &decided).await {
                        let _ = tx.send(est).await;
                    }
                });
                if let Ok(mut list) = child_aborts.lock() {
                    list.push(child.abort_handle());
                }
            }
        });
        guard.push(h.abort_handle());
    }

    // 2. Active / simultaneous-open dialer arms (deduped remote candidates,
    // hard-capped at 8 targets as defense-in-depth alongside SignalBlob caps).
    const MAX_TCP_DIAL_TARGETS: usize = 8;
    let (dial_done_tx, mut dial_done_rx) = mpsc::channel::<()>(1);
    let mut seen_targets = HashSet::new();
    for (kind, target) in remote_cands {
        if seen_targets.len() >= MAX_TCP_DIAL_TARGETS {
            break;
        }
        if !seen_targets.insert(target) {
            continue;
        }
        let local_port = if target.is_ipv4() { v4_port } else { v6_port };
        let keys = keys.clone();
        let decided = transport_decided.clone();
        let tx = win_tx.clone();
        let _done_token = dial_done_tx.clone();
        let h = tokio::spawn(async move {
            let _token = _done_token;
            // Staggered retries boost simultaneous-open punch success across
            // NATs that drop early SYNs before the peer's pinhole opens.
            let schedule_ms: &[u64] = &[0, 250, 700, 1500];
            for (idx, &delay_ms) in schedule_ms.iter().enumerate() {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let bind_port = if kind == TcpCandidateKind::Host && idx == 1 {
                    None
                } else {
                    local_port
                };
                if let Ok(stream) = dial_once(target, bind_port).await {
                    if let Some(est) = run_handshake(stream, role, &keys, &decided).await {
                        let _ = tx.send(est).await;
                        return;
                    }
                }
            }
        });
        guard.push(h.abort_handle());
    }

    drop(dial_done_tx);
    drop(win_tx);

    // Absolute punch deadline, shortened once all active dialers have finished
    // (leaving a brief passive tail for late inbound peer connects).
    let overall_deadline = Instant::now() + TCP_PUNCH_DEADLINE;
    let mut deadline = overall_deadline;
    let mut dialers_done = false;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        tokio::select! {
            res = win_rx.recv() => {
                return res;
            }
            _ = dial_done_rx.recv(), if !dialers_done => {
                dialers_done = true;
                let tail = Instant::now() + TCP_PASSIVE_TAIL;
                if tail < deadline {
                    deadline = tail;
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                return None;
            }
        }
    }
}

pub(crate) enum TcpSendCmd {
    Frame(Vec<u8>, OwnedSemaphorePermit, oneshot::Sender<Result<(), P2pError>>),
    Close,
}

fn make_nonce(seq: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..12].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

async fn write_encrypted_record<W: AsyncWriteExt + Unpin>(
    wr: &mut W,
    key: &LessSafeKey,
    seq: &mut u64,
    rec_type: u8,
    payload: &[u8],
) -> Result<(), String> {
    let mut buf = Vec::with_capacity(1 + payload.len() + CHACHA20_POLY1305.tag_len());
    buf.push(rec_type);
    buf.extend_from_slice(payload);

    let cipher_len = (buf.len() + CHACHA20_POLY1305.tag_len()) as u32;
    let len_bytes = cipher_len.to_be_bytes();
    let nonce = make_nonce(*seq);
    *seq = seq.checked_add(1).ok_or_else(|| "tcp nonce exhausted".to_string())?;

    key.seal_in_place_append_tag(nonce, Aad::from(&len_bytes), &mut buf)
        .map_err(|_| "tcp aead seal failed".to_string())?;

    let mut wire = Vec::with_capacity(4 + buf.len());
    wire.extend_from_slice(&len_bytes);
    wire.extend_from_slice(&buf);
    tokio::time::timeout(TCP_WRITE_TIMEOUT, wr.write_all(&wire))
        .await
        .map_err(|_| "tcp write stalled (timeout)".to_string())?
        .map_err(|e| format!("tcp write error: {e}"))
}

async fn read_encrypted_record<R: AsyncReadExt + Unpin>(
    rd: &mut R,
    key: &LessSafeKey,
    seq: &mut u64,
    rx_budget: &Arc<Semaphore>,
) -> Result<(u8, Vec<u8>, OwnedSemaphorePermit), String> {
    let mut len_bytes = [0u8; 4];
    rd.read_exact(&mut len_bytes)
        .await
        .map_err(|e| format!("tcp read closed: {e}"))?;
    let cipher_len = u32::from_be_bytes(len_bytes) as usize;
    let min_len = 1 + CHACHA20_POLY1305.tag_len();
    let max_len = 1 + MAX_FRAME + CHACHA20_POLY1305.tag_len();
    if cipher_len < min_len || cipher_len > max_len {
        return Err(format!("tcp bad record len: {cipher_len}"));
    }
    let permit = rx_budget
        .clone()
        .acquire_many_owned(cipher_len as u32)
        .await
        .map_err(|_| "tcp rx budget closed".to_string())?;
    let mut buf = vec![0u8; cipher_len];
    rd.read_exact(&mut buf)
        .await
        .map_err(|e| format!("tcp read body: {e}"))?;
    let nonce = make_nonce(*seq);
    *seq = seq.checked_add(1).ok_or_else(|| "tcp rx nonce exhausted".to_string())?;
    let plain = key
        .open_in_place(nonce, Aad::from(&len_bytes), &mut buf)
        .map_err(|_| "tcp aead open failed".to_string())?;
    let rec_type = plain[0];
    let payload = plain[1..].to_vec();
    Ok((rec_type, payload, permit))
}

struct AbortOneOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOneOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Drive an established Direct-TCP connection until clean close or path death.
/// Surfaces inbound `PathEvent::Frame`s and emits `PathEvent::Failed` on error
/// or heartbeat timeout (so the orchestrator seamlessly falls back to relay).
///
/// Teardown safety:
/// - `shutdown_rx` wakes this task immediately even if `cmd_rx` or `event_tx`
///   is full (zero deadlock).
/// - The reader subtask is owned by `AbortOneOnDrop`, so aborting this task
///   immediately closes the socket and frees all permits.
/// - Inbound and outbound arms share fair polling (no `biased;` starvation).
pub(crate) async fn drive_established(
    est: EstablishedTcp,
    mut cmd_rx: mpsc::Receiver<TcpSendCmd>,
    event_tx: mpsc::Sender<PathEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut handover_rx: watch::Receiver<()>,
    probe_observer: Option<ProbeObserver>,
) {
    let (mut rd, mut wr) = est.stream.into_split();

    // Reader task: bounded by `TCP_RX_CAP` byte permits + 32-entry data channel.
    // Control records (PING/PONG/CLOSE/errors) travel on a separate channel so
    // bulk download frames filling `rx_frame_rx` or `event_tx` never stall PONG
    // replies and trigger false "tcp path probe timed out" relay fallbacks.
    let rx_budget = Arc::new(Semaphore::new(TCP_RX_CAP));
    let (rx_frame_tx, mut rx_frame_rx) =
        mpsc::channel::<(Vec<u8>, OwnedSemaphorePermit)>(32);
    let (rx_ctrl_tx, mut rx_ctrl_rx) =
        mpsc::channel::<Result<(u8, Vec<u8>), String>>(32);
    let rx_key = est.rx_key;
    let rx_budget_clone = rx_budget.clone();
    let read_task = tokio::spawn(async move {
        let mut rx_seq = 0u64;
        loop {
            match read_encrypted_record(&mut rd, &rx_key, &mut rx_seq, &rx_budget_clone).await {
                Ok((REC_FRAME, frame, rx_permit)) => {
                    if rx_frame_tx.send((frame, rx_permit)).await.is_err() {
                        break;
                    }
                }
                Ok((rec_type, payload, _rx_permit)) => {
                    if rx_ctrl_tx.send(Ok((rec_type, payload))).await.is_err() {
                        break;
                    }
                    if rec_type == REC_CLOSE {
                        break;
                    }
                }
                Err(e) => {
                    let _ = rx_ctrl_tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });
    let _read_guard = AbortOneOnDrop(read_task.abort_handle());

    let tx_key = est.tx_key;
    let mut tx_seq = 0u64;
    let mut last_data_at = Instant::now();
    let mut last_rx_at = Instant::now();
    let mut probe = PathProbe::with_observer(crate::transport::TransportKind::Tcp, probe_observer);
    let mut next_ping_at = Instant::now() + TCP_PING_ACTIVE;

    let outcome: Result<(), String> = loop {
        if *shutdown_rx.borrow() {
            let _ = tokio::time::timeout(
                TCP_CLOSE_WRITE_TIMEOUT,
                write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_CLOSE, &[]),
            )
            .await;
            break Ok(());
        }
        let now = Instant::now();
        if probe.expired(now) {
            break Err("tcp path probe timed out".into());
        }
        if probe.confirmation_due() {
            let token = probe.next_token();
            if let Err(e) = write_encrypted_record(
                &mut wr, &tx_key, &mut tx_seq, REC_PING, &token.to_be_bytes(),
            ).await {
                break Err(e);
            }
            let sent_at = Instant::now();
            probe.sent(token, sent_at, TCP_PING_TIMEOUT);
            next_ping_at = sent_at + TCP_PING_ACTIVE;
        }
        let wake = probe.wake_at().unwrap_or(next_ping_at);
        let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(wake));

        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = tokio::time::timeout(
                        TCP_CLOSE_WRITE_TIMEOUT,
                        write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_CLOSE, &[]),
                    )
                    .await;
                    break Ok(());
                }
            }
            Ok(()) = handover_rx.changed() => {
                probe.begin_handover(Instant::now());
            }
            ctrl = rx_ctrl_rx.recv() => {
                match ctrl {
                    Some(Ok((REC_PING, payload))) => {
                        last_rx_at = Instant::now();
                        if payload.len() == 8 {
                            if let Err(e) = write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_PONG, &payload).await {
                                break Err(e);
                            }
                        }
                    }
                    Some(Ok((REC_PONG, payload))) => {
                        last_rx_at = Instant::now();
                        if let Ok(bytes) = payload.try_into() {
                            if let Some((rtt, handover)) = probe.receive(u64::from_be_bytes(bytes), last_rx_at) {
                                tracing::trace!(rtt_ms = rtt.as_millis() as u64, handover, "p2p tcp pong");
                            }
                        }
                    }
                    Some(Ok((REC_CLOSE, _))) => {
                        break Err("tcp channel closed by peer".into());
                    }
                    Some(Ok((other, _))) => {
                        break Err(format!("tcp unknown record type {other}"));
                    }
                    Some(Err(e)) => break Err(e),
                    None => break Err("tcp reader exited".into()),
                }
            }
            rx = rx_frame_rx.recv() => {
                match rx {
                    Some((frame, _rx_permit)) => {
                        last_data_at = Instant::now();
                        last_rx_at = last_data_at;
                        probe.note_inbound_frame();
                        // Race event delivery against shutdown AND control
                        // records so a backpressured consumer (e.g. browser
                        // draining large file download chunks) never blocks
                        // REC_PING/REC_PONG heartbeats or Close.
                        let mut frame_opt = Some(frame);
                        let mut delivery_err: Option<Result<(), String>> = None;
                        while let Some(pending_frame) = frame_opt.take() {
                            tokio::select! {
                                biased;
                                _ = shutdown_rx.changed() => {
                                    if *shutdown_rx.borrow() {
                                        let _ = tokio::time::timeout(
                                            TCP_CLOSE_WRITE_TIMEOUT,
                                            write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_CLOSE, &[]),
                                        )
                                        .await;
                                        delivery_err = Some(Ok(()));
                                    } else {
                                        frame_opt = Some(pending_frame);
                                    }
                                }
                                ctrl = rx_ctrl_rx.recv() => {
                                    match ctrl {
                                        Some(Ok((REC_PING, payload))) => {
                                            last_rx_at = Instant::now();
                                            if payload.len() == 8 {
                                                if let Err(e) = write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_PONG, &payload).await {
                                                    delivery_err = Some(Err(e));
                                                    break;
                                                }
                                            }
                                            frame_opt = Some(pending_frame);
                                        }
                                        Some(Ok((REC_PONG, payload))) => {
                                            last_rx_at = Instant::now();
                                            if let Ok(bytes) = payload.try_into() {
                                                let _ = probe.receive(u64::from_be_bytes(bytes), last_rx_at);
                                            }
                                            frame_opt = Some(pending_frame);
                                        }
                                        Some(Ok((REC_CLOSE, _))) => {
                                            delivery_err = Some(Err("tcp channel closed by peer".into()));
                                        }
                                        Some(Ok((other, _))) => {
                                            delivery_err = Some(Err(format!("tcp unknown record type {other}")));
                                        }
                                        Some(Err(e)) => {
                                            delivery_err = Some(Err(e));
                                        }
                                        None => {
                                            delivery_err = Some(Err("tcp reader exited".into()));
                                        }
                                    }
                                }
                                permit = event_tx.reserve() => {
                                    match permit {
                                        Ok(permit) => {
                                            permit.send(PathEvent::Frame(pending_frame));
                                        }
                                        Err(_) => {
                                            delivery_err = Some(Ok(()));
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(res) = delivery_err {
                            break res;
                        }
                    }
                    None => break Err("tcp reader exited".into()),
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(TcpSendCmd::Frame(frame, _tx_permit, done)) => {
                        if frame.is_empty() {
                            let _ = done.send(Err(P2pError::Failed("empty frame".into())));
                            continue;
                        }
                        if frame.len() > MAX_FRAME {
                            let _ = done.send(Err(P2pError::Failed(format!(
                                "frame exceeds max size ({} > {})",
                                frame.len(),
                                MAX_FRAME
                            ))));
                            continue;
                        }
                        let res = write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_FRAME, &frame).await;
                        last_data_at = Instant::now();
                        match res {
                            Ok(()) => {
                                let _ = done.send(Ok(()));
                            }
                            Err(e) => {
                                let _ = done.send(Err(P2pError::Failed(e.clone())));
                                break Err(e);
                            }
                        }
                    }
                    Some(TcpSendCmd::Close) | None => {
                        let _ = tokio::time::timeout(
                            TCP_CLOSE_WRITE_TIMEOUT,
                            write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_CLOSE, &[]),
                        )
                        .await;
                        break Ok(());
                    }
                }
            }
            _ = sleep => {
                let now = Instant::now();
                if probe.idle() {
                    let idle = now.duration_since(last_data_at) >= TCP_IDLE_THRESHOLD;
                    let interval = if idle { TCP_PING_IDLE } else { TCP_PING_ACTIVE };
                    let timeout = if idle { TCP_PING_TIMEOUT } else { TCP_PING_TIMEOUT_ACTIVE };
                    if now.duration_since(last_rx_at) >= interval {
                        let token = probe.next_token();
                        if let Err(e) = write_encrypted_record(&mut wr, &tx_key, &mut tx_seq, REC_PING, &token.to_be_bytes()).await {
                            break Err(e);
                        }
                        probe.sent(token, Instant::now(), timeout);
                    }
                    next_ping_at = now + interval;
                }
            }
        }
    };

    drop(_read_guard);
    if let Err(reason) = outcome {
        tracing::debug!(peer = %est.peer_addr, "p2p tcp driver exit: {}", reason);
        let _ = tokio::time::timeout(Duration::from_millis(500), event_tx.send(PathEvent::Failed(reason))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_blob(ufrag: &str, pwd: &str, fp: &str, tcp_cands: Vec<String>) -> SignalBlob {
        SignalBlob {
            ufrag: ufrag.into(),
            pwd: pwd.into(),
            fingerprint: fp.into(),
            candidates: vec!["candidate:1 1 udp 1 127.0.0.1 40000 typ host".into()],
            stun_hint: None,
            downlink_acked: None,
            downlink_3b: None,
            downlink_base: None,
            switch_dwell_ms: None,
            switch_dwell_ack_ms: None,
            tcp_candidates: tcp_cands,
            tcp_proto: Some(signal::DIRECT_TCP_PROTO_V1),
            net_kind: Some("cellular".into()),
        }
    }

    #[tokio::test]
    async fn tcp_punch_handshake_and_encrypted_frame_round_trip() {
        let l_ctrl = TcpListenerSet::bind();
        let l_answ = TcpListenerSet::bind();
        let p_ctrl = l_ctrl.v4_port().unwrap();
        let p_answ = l_answ.v4_port().unwrap();

        let blob_c = test_blob(
            "ctrl-ufrag",
            "ctrl-pwd-secret",
            "sha-256 AA:BB:CC",
            vec![format!("host:127.0.0.1:{p_ctrl}")],
        );
        let blob_a = test_blob(
            "answ-ufrag",
            "answ-pwd-secret",
            "sha-256 DD:EE:FF",
            vec![format!("host:127.0.0.1:{p_answ}")],
        );

        let dec_c = Arc::new(AtomicBool::new(false));
        let dec_a = Arc::new(AtomicBool::new(false));
        let (est_c, est_a) = tokio::join!(
            punch_and_connect(l_ctrl, Role::Controlling, blob_c.clone(), blob_a.clone(), dec_c),
            punch_and_connect(l_answ, Role::Answering, blob_a, blob_c, dec_a),
        );
        let est_c = est_c.expect("controlling tcp connected");
        let est_a = est_a.expect("answering tcp connected");

        let (tx_c, rx_c) = mpsc::channel(32);
        let (ev_tx_c, mut ev_rx_c) = mpsc::channel(32);
        let (_sd_tx_c, sd_rx_c) = watch::channel(false);
        tokio::spawn(drive_established(est_c, rx_c, ev_tx_c, sd_rx_c, watch::channel(()).1, None));

        let (tx_a, rx_a) = mpsc::channel(32);
        let (ev_tx_a, mut ev_rx_a) = mpsc::channel(32);
        let (_sd_tx_a, sd_rx_a) = watch::channel(false);
        tokio::spawn(drive_established(est_a, rx_a, ev_tx_a, sd_rx_a, watch::channel(()).1, None));

        let budget = Arc::new(Semaphore::new(8 * 1024 * 1024));

        // Send a 300 KiB frame (larger than any UDP/SCTP fragment) both ways.
        let payload: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        let permit = budget.clone().try_acquire_many_owned(payload.len() as u32).unwrap();
        let (done_tx, done_rx) = oneshot::channel();
        tx_c.send(TcpSendCmd::Frame(payload.clone(), permit, done_tx))
            .await
            .unwrap();
        done_rx.await.unwrap().expect("send ok");

        match tokio::time::timeout(Duration::from_secs(5), ev_rx_a.recv())
            .await
            .unwrap()
        {
            Some(PathEvent::Frame(got)) => assert_eq!(got, payload),
            other => panic!("expected frame, got {other:?}"),
        }

        let reply = b"hello-from-omtc-over-tcp".to_vec();
        let permit2 = budget.clone().try_acquire_many_owned(reply.len() as u32).unwrap();
        let (done_tx2, done_rx2) = oneshot::channel();
        tx_a.send(TcpSendCmd::Frame(reply.clone(), permit2, done_tx2))
            .await
            .unwrap();
        done_rx2.await.unwrap().expect("reply send ok");

        match tokio::time::timeout(Duration::from_secs(5), ev_rx_c.recv())
            .await
            .unwrap()
        {
            Some(PathEvent::Frame(got)) => assert_eq!(got, reply),
            other => panic!("expected reply frame, got {other:?}"),
        }

        let _ = tx_c.send(TcpSendCmd::Close).await;
        // Peer should detect clean close promptly.
        match tokio::time::timeout(Duration::from_secs(3), ev_rx_a.recv())
            .await
            .unwrap()
        {
            Some(PathEvent::Failed(_)) | None => {}
            other => panic!("expected close/failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tcp_handshake_rejects_wrong_credentials() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let blob_c = test_blob("ctrl-ufrag", "ctrl-pwd-A", "sha-256 AA", vec![]);
        let blob_a_real = test_blob("answ-ufrag", "answ-pwd-REAL", "sha-256 BB", vec![]);
        let blob_a_forged = test_blob("answ-ufrag", "answ-pwd-WRONG", "sha-256 BB", vec![]);

        let keys_c = derive_session_keys(Role::Controlling, &blob_c, &blob_a_forged);
        let keys_a = derive_session_keys(Role::Answering, &blob_a_real, &blob_c);
        let dec_c = AtomicBool::new(false);
        let dec_a = AtomicBool::new(false);

        let (dial_res, accept_res) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let s_ctrl = dial_res.unwrap();
        let (s_answ, _) = accept_res.unwrap();

        // Explicit rejection: BOTH handshakes must actively return `None` quickly
        // (not merely time out) and leave `transport_decided == false`.
        let (res_c, res_a) = tokio::time::timeout(
            Duration::from_secs(2),
            async {
                tokio::join!(
                    run_handshake(s_ctrl, Role::Controlling, &keys_c, &dec_c),
                    run_handshake(s_answ, Role::Answering, &keys_a, &dec_a),
                )
            },
        )
        .await
        .expect("wrong-credential handshake must actively reject, not hang");
        assert!(res_c.is_none(), "controlling must reject forged peer");
        assert!(res_a.is_none(), "answering must reject mismatched peer");
        assert!(!dec_c.load(Ordering::Acquire), "rejected handshake must not claim winner");
        assert!(!dec_a.load(Ordering::Acquire), "rejected handshake must not claim winner");
    }

    #[tokio::test]
    async fn stalled_hello_does_not_burn_winner_for_valid_sibling() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let blob_c = test_blob("ctrl-ufrag", "ctrl-pwd-OK", "sha-256 AA", vec![]);
        let blob_a = test_blob("answ-ufrag", "answ-pwd-OK", "sha-256 BB", vec![]);
        let keys_c = Arc::new(derive_session_keys(Role::Controlling, &blob_c, &blob_a));
        let keys_a = Arc::new(derive_session_keys(Role::Answering, &blob_a, &blob_c));
        let dec_c = Arc::new(AtomicBool::new(false));
        let dec_a = Arc::new(AtomicBool::new(false));

        // Connection 1 sends a valid Hello from Answering, then stalls before Confirm.
        let (bad_a, bad_c_pair) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let bad_a = bad_a.unwrap();
        let (bad_c, _) = bad_c_pair.unwrap();
        let bad_nonce: [u8; 16] = [0x42; 16];
        let bad_tag = hmac_tag(&keys_a.auth_a2c, &[b"hello", &[ROLE_ANSWERING], &bad_nonce]);
        let mut hello = [0u8; HELLO_LEN];
        hello[0..4].copy_from_slice(&HANDSHAKE_MAGIC);
        hello[4] = HANDSHAKE_VER;
        hello[5] = ROLE_ANSWERING;
        hello[6..22].copy_from_slice(&bad_nonce);
        hello[22..54].copy_from_slice(&bad_tag);
        let mut bad_a = bad_a;
        bad_a.write_all(&hello).await.unwrap();

        let kc1 = keys_c.clone();
        let dc1 = dec_c.clone();
        let stalled_task = tokio::spawn(async move {
            run_handshake(bad_c, Role::Controlling, &kc1, &dc1).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Stalled Hello must NOT have claimed `dec_c`!
        assert!(!dec_c.load(Ordering::Acquire));

        // Connection 2 completes full Hello + Confirm and MUST win cleanly!
        let (good_a, good_c_pair) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let good_a = good_a.unwrap();
        let (good_c, _) = good_c_pair.unwrap();
        let (res_c, res_a) = tokio::time::timeout(
            Duration::from_secs(2),
            async {
                tokio::join!(
                    run_handshake(good_c, Role::Controlling, &keys_c, &dec_c),
                    run_handshake(good_a, Role::Answering, &keys_a, &dec_a),
                )
            },
        )
        .await
        .expect("valid sibling must win despite stalled hello");
        assert!(res_c.is_some());
        assert!(res_a.is_some());
        stalled_task.abort();
    }

    #[tokio::test]
    async fn tcp_ping_replied_promptly_while_event_channel_is_backpressured() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let blob_c = test_blob("ctrl-ufrag", "ctrl-pwd-OK", "sha-256 AA", vec![]);
        let blob_a = test_blob("answ-ufrag", "answ-pwd-OK", "sha-256 BB", vec![]);
        let keys_c = Arc::new(derive_session_keys(Role::Controlling, &blob_c, &blob_a));
        let keys_a = Arc::new(derive_session_keys(Role::Answering, &blob_a, &blob_c));
        let dec_c = Arc::new(AtomicBool::new(false));
        let dec_a = Arc::new(AtomicBool::new(false));
        let (s_c, accept_res) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (s_a, _) = accept_res.unwrap();
        let (est_c, est_a) = tokio::join!(
            run_handshake(s_c.unwrap(), Role::Controlling, &keys_c, &dec_c),
            run_handshake(s_a, Role::Answering, &keys_a, &dec_a),
        );
        let est_c = est_c.unwrap();
        let est_a = est_a.unwrap();

        // Tiny event_tx capacity=1 on receiver so the second inbound frame backpressures drive_established.
        let (_cmd_tx, cmd_rx) = mpsc::channel(4);
        let (event_tx, mut event_rx) = mpsc::channel(1);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_handover_tx, handover_rx) = watch::channel(());
        let driver = tokio::spawn(drive_established(
            est_c,
            cmd_rx,
            event_tx,
            shutdown_rx,
            handover_rx,
            None,
        ));

        let (mut peer_rd, mut peer_wr) = est_a.stream.into_split();
        let mut peer_tx_seq = 0u64;
        let mut peer_rx_seq = 0u64;
        let peer_budget = Arc::new(Semaphore::new(TCP_RX_CAP));

        // Fill event_tx (cap=1) and leave a second frame blocked on event_tx.reserve().
        write_encrypted_record(&mut peer_wr, &est_a.tx_key, &mut peer_tx_seq, REC_FRAME, b"chunk-1")
            .await
            .unwrap();
        write_encrypted_record(&mut peer_wr, &est_a.tx_key, &mut peer_tx_seq, REC_FRAME, b"chunk-2")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Send REC_PING while event_tx is completely full: receiver MUST still reply with REC_PONG promptly!
        let token = 0x1122_3344_5566_7788u64;
        write_encrypted_record(
            &mut peer_wr,
            &est_a.tx_key,
            &mut peer_tx_seq,
            REC_PING,
            &token.to_be_bytes(),
        )
        .await
        .unwrap();

        let (rec_type, payload, _) = tokio::time::timeout(
            Duration::from_secs(2),
            read_encrypted_record(&mut peer_rd, &est_a.rx_key, &mut peer_rx_seq, &peer_budget),
        )
        .await
        .expect("REC_PONG must arrive promptly even while event_tx is full")
        .unwrap();
        assert_eq!(rec_type, REC_PONG);
        assert_eq!(payload, token.to_be_bytes());

        // Drain frames cleanly and shut down.
        let ev1 = event_rx.recv().await.unwrap();
        let ev2 = event_rx.recv().await.unwrap();
        assert!(matches!(ev1, PathEvent::Frame(f) if f == b"chunk-1"));
        assert!(matches!(ev2, PathEvent::Frame(f) if f == b"chunk-2"));
        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), driver).await;
    }
}
