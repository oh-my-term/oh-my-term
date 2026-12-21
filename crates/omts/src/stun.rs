//! Minimal STUN Binding responder for P2P candidate gathering (#208 §3).
//!
//! Hand-rolled on purpose: omts takes **no new dependency** for this (the
//! endpoint stacks — str0m — live in omtc-lib / the omtn driver crate). The
//! responder speaks exactly one method (Binding, RFC 5389 §10.1 with the
//! RFC 8489 hardening posture): one request in, one XOR-MAPPED-ADDRESS
//! response out (IPv4 and IPv6), nothing stateful.
//!
//! Serves both UDP (for WebRTC ICE) and best-effort TCP on the same port
//! (for Direct-TCP hole punching — especially under China Telecom cellular
//! UDP policing). Resource discipline (design record §3): dedicated blocking
//! threads, never touching the tokio relay runtime; strict concurrency cap
//! plus per-IP token bucket ahead of the global pps budget.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const MAGIC_COOKIE: u32 = 0x2112_A442;
const ATTR_XOR_MAPPED: u16 = 0x0020;

/// Hard limits for the responder threads. Numbers are deliberately small:
/// legitimate ICE/TCP gathering from a viewer+omtc pair is a handful of Binding
/// requests per attempt.
const GLOBAL_BUDGET_PACKETS_PER_SEC: u64 = 400;
const PER_IP_PACKETS_PER_SEC: u64 = 5;
const PER_IP_BURST: u64 = 10;
const MAX_PACKET: usize = 548; // RFC 8489 §5
const MAX_TCP_STUN_CONNS: usize = 32;
const TCP_STUN_IO_TIMEOUT: Duration = Duration::from_secs(2);

pub struct StunConfig {
    /// Bind address, e.g. `0.0.0.0:3478`. Must be a non-privileged port — the
    /// omts container runs as an unprivileged user with dropped caps.
    pub listen: SocketAddr,
}

/// Canonicalize IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) on dual-stack
/// sockets so IPv4 gatherers always receive family `0x01` (IPv4) XOR-MAPPED.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// Build a Binding Success response for `from`, echoing the request's
/// transaction id. Supports both IPv4 and IPv6 per RFC 5389 §15.2.
/// Returns None when `req` is not a well-formed Binding request (drop silently).
pub fn build_binding_response(req: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
    if req.len() < 20 || req.len() > MAX_PACKET {
        return None;
    }
    // RFC 8489 §5: the length field (bytes 2..4) counts the bytes after the
    // 20-byte header. A datagram shorter than its declared message is
    // truncated or malformed — e.g. an oversized datagram clipped to the
    // receive buffer (issue #16 B2 §5.2) — and is dropped. Trailing bytes past
    // the declared message are tolerated (a transport may pad); they are never
    // parsed.
    let declared_len = 20 + u16::from_be_bytes([req[2], req[3]]) as usize;
    if declared_len > req.len() {
        return None;
    }
    let msg_type = u16::from_be_bytes([req[0], req[1]]);
    if msg_type != BINDING_REQUEST {
        return None;
    }
    let attr_len = u16::from_be_bytes([req[2], req[3]]) as usize;
    if !attr_len.is_multiple_of(4) || 20 + attr_len > req.len() {
        return None;
    }
    let cookie = u32::from_be_bytes([req[4], req[5], req[6], req[7]]);
    if cookie != MAGIC_COOKIE {
        return None;
    }
    let txid = &req[8..20];
    let xport = from.port() ^ (MAGIC_COOKIE >> 16) as u16;

    match canonical_ip(from.ip()) {
        IpAddr::V4(v4) => {
            let mut out = Vec::with_capacity(32);
            out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
            out.extend_from_slice(&12u16.to_be_bytes()); // 4 attr hdr + 8 value
            out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
            out.extend_from_slice(txid);
            out.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
            out.extend_from_slice(&8u16.to_be_bytes());
            out.push(0); // reserved
            out.push(0x01); // IPv4
            out.extend_from_slice(&xport.to_be_bytes());
            let oct = v4.octets();
            out.extend_from_slice(&[oct[0] ^ 0x21, oct[1] ^ 0x12, oct[2] ^ 0xA4, oct[3] ^ 0x42]);
            Some(out)
        }
        IpAddr::V6(v6) => {
            // RFC 5389 §15.2: X-Address = Address XOR (magic_cookie || txid).
            let mut out = Vec::with_capacity(44);
            out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
            out.extend_from_slice(&24u16.to_be_bytes()); // 4 attr hdr + 20 value
            out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
            out.extend_from_slice(txid);
            out.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
            out.extend_from_slice(&20u16.to_be_bytes());
            out.push(0); // reserved
            out.push(0x02); // IPv6
            out.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(txid);
            for (o, m) in v6.octets().iter().zip(mask) {
                out.push(o ^ m);
            }
            Some(out)
        }
    }
}

struct TokenBucket {
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    fn new(burst: u64) -> Self {
        Self {
            tokens: burst as f64,
            last: Instant::now(),
        }
    }
    fn take(&mut self, rate_per_sec: f64, burst: f64) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + (now - self.last).as_secs_f64() * rate_per_sec).min(burst);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Spawn the UDP STUN responder thread and a best-effort TCP STUN responder on
/// the same port. UDP bind failures abort startup (explicit config error); TCP
/// bind failures warn and leave UDP STUN running.
pub fn spawn(config: StunConfig) -> std::io::Result<()> {
    let socket = UdpSocket::bind(config.listen)?;
    let port = socket.local_addr()?;
    tracing::info!("p2p STUN UDP responder listening on {}", port);

    let global_counter = Arc::new(AtomicU64::new(0));
    let global_reset = Arc::new(AtomicU64::new(0));
    let per_ip: Arc<Mutex<HashMap<IpAddr, TokenBucket>>> = Arc::new(Mutex::new(HashMap::new()));

    let gc_udp = global_counter.clone();
    let gr_udp = global_reset.clone();
    let ip_udp = per_ip.clone();
    std::thread::Builder::new()
        .name("omts-stun".into())
        .spawn(move || {
            // One byte past the cap: an oversized datagram then arrives with
            // n > MAX_PACKET and is rejected by build_binding_response, instead
            // of being silently clipped to the cap and answered.
            let mut buf = [0u8; MAX_PACKET + 1];
            loop {
                let (n, from) = match socket.recv_from(&mut buf) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("stun recv error: {}", e);
                        continue;
                    }
                };
                if !allow(&gc_udp, &gr_udp, &ip_udp, from.ip()) {
                    continue;
                }
                if let Some(resp) = build_binding_response(&buf[..n], from) {
                    let _ = socket.send_to(&resp, from);
                }
            }
        })
        .expect("spawn stun thread");

    // Best-effort TCP STUN responder on the same port (TCP hole-punch srflx
    // gathering). Shares the per-IP + global rate budgets and caps concurrent
    // connections so slowloris cannot starve the host.
    match TcpListener::bind(port) {
        Ok(listener) => {
            tracing::info!("p2p STUN TCP responder listening on {}", port);
            spawn_tcp_responder(listener, global_counter, global_reset, per_ip);
        }
        Err(e) => {
            tracing::warn!(
                "p2p STUN TCP responder failed to bind {} ({}) — continuing with UDP STUN only",
                port,
                e
            );
        }
    }
    Ok(())
}

struct PermitGuard(Arc<AtomicUsize>);
impl Drop for PermitGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn spawn_tcp_responder(
    listener: TcpListener,
    global_counter: Arc<AtomicU64>,
    global_reset: Arc<AtomicU64>,
    per_ip: Arc<Mutex<HashMap<IpAddr, TokenBucket>>>,
) {
    let active_conns = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("omts-stun-tcp".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                let (stream, from) = match incoming {
                    Ok(s) => match s.peer_addr() {
                        Ok(addr) => (s, addr),
                        Err(_) => continue,
                    },
                    Err(e) => {
                        tracing::debug!("stun tcp accept error: {}", e);
                        continue;
                    }
                };
                if !allow(&global_counter, &global_reset, &per_ip, canonical_ip(from.ip())) {
                    continue;
                }
                // Concurrency cap: drop excess connections immediately instead
                // of spawning unbounded threads.
                let prev = active_conns.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_TCP_STUN_CONNS {
                    active_conns.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                let permit = PermitGuard(active_conns.clone());
                if std::thread::Builder::new()
                    .name("omts-stun-tcp-conn".into())
                    .spawn(move || {
                        let _permit = permit;
                        handle_tcp_stun_conn(stream, from);
                    })
                    .is_err()
                {
                    // `permit` was moved into closure only on Ok; on Err it
                    // was dropped by `spawn` failure, releasing the slot.
                }
            }
        })
        .expect("spawn stun tcp thread");
}

fn read_exact_deadline(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> bool {
    let mut off = 0;
    while off < buf.len() {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if rem.is_zero() || stream.set_read_timeout(Some(rem)).is_err() {
            return false;
        }
        match stream.read(&mut buf[off..]) {
            Ok(0) => return false,
            Ok(n) => off += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

fn write_all_deadline(stream: &mut TcpStream, buf: &[u8], deadline: Instant) -> bool {
    let mut off = 0;
    while off < buf.len() {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if rem.is_zero() || stream.set_write_timeout(Some(rem)).is_err() {
            return false;
        }
        match stream.write(&buf[off..]) {
            Ok(0) => return false,
            Ok(n) => off += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

fn handle_tcp_stun_conn(mut stream: TcpStream, from: SocketAddr) {
    let deadline = Instant::now() + TCP_STUN_IO_TIMEOUT;
    let _ = stream.set_nodelay(true);

    // Read the 20-byte STUN header under an absolute connection deadline and
    // validate method + cookie + declared length BEFORE reading any body.
    let mut hdr = [0u8; 20];
    if !read_exact_deadline(&mut stream, &mut hdr, deadline) {
        return;
    }
    let msg_type = u16::from_be_bytes([hdr[0], hdr[1]]);
    let attr_len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
    let cookie = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if msg_type != BINDING_REQUEST
        || cookie != MAGIC_COOKIE
        || !attr_len.is_multiple_of(4)
        || 20 + attr_len > MAX_PACKET
    {
        return;
    }
    let mut req = Vec::with_capacity(20 + attr_len);
    req.extend_from_slice(&hdr);
    if attr_len > 0 {
        let mut attrs = vec![0u8; attr_len];
        if !read_exact_deadline(&mut stream, &mut attrs, deadline) {
            return;
        }
        req.extend_from_slice(&attrs);
    }
    if let Some(resp) = build_binding_response(&req, from) {
        let _ = write_all_deadline(&mut stream, &resp, deadline);
    }
}

fn allow(
    global_counter: &Arc<AtomicU64>,
    global_reset: &Arc<AtomicU64>,
    per_ip: &Arc<Mutex<HashMap<IpAddr, TokenBucket>>>,
    ip: IpAddr,
) -> bool {
    // Per-IP token bucket FIRST (bounded map: evict when large — flood
    // sources churn, legit gatherers are few). Review ordering: when the
    // global budget ran before this check, a single flooding IP spent its
    // 400 packets/s of mostly rate-rejected traffic against the SHARED
    // budget and starved every other source's gatherers.
    let mut map = per_ip.lock().unwrap();
    if map.len() > 4096 {
        map.clear();
    }
    if !map
        .entry(ip)
        .or_insert_with(|| TokenBucket::new(PER_IP_BURST))
        .take(PER_IP_PACKETS_PER_SEC as f64, PER_IP_BURST as f64)
    {
        return false;
    }
    drop(map);
    // Global budget (packets that SURVIVED the per-IP gate): simple
    // fixed-window counter (worst case 2x burst across a window edge —
    // acceptable for a DoS backstop).
    let window = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last_window = global_reset.load(Ordering::Relaxed);
    if window != last_window {
        global_reset.store(window, Ordering::Relaxed);
        global_counter.store(0, Ordering::Relaxed);
    }
    global_counter.fetch_add(1, Ordering::Relaxed) < GLOBAL_BUDGET_PACKETS_PER_SEC
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding_request(txid: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
        v.extend_from_slice(&0u16.to_be_bytes());
        v.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        v.extend_from_slice(txid);
        v
    }

    #[test]
    fn builds_xor_mapped_response() {
        let from: SocketAddr = "203.0.113.7:49152".parse().unwrap();
        let req = binding_request(&[9u8; 12]);
        let resp = build_binding_response(&req, from).unwrap();
        assert_eq!(u16::from_be_bytes([resp[0], resp[1]]), BINDING_SUCCESS);
        assert_eq!(&resp[8..20], &[9u8; 12]); // txid echoed
        assert_eq!(u16::from_be_bytes([resp[20], resp[21]]), ATTR_XOR_MAPPED);
        assert_eq!(u16::from_be_bytes([resp[22], resp[23]]), 8); // value length
        assert_eq!(resp[24], 0x00); // reserved
        assert_eq!(resp[25], 0x01); // family IPv4
        let xport = u16::from_be_bytes([resp[26], resp[27]]);
        assert_eq!(xport ^ (MAGIC_COOKIE >> 16) as u16, from.port());
        let xaddr = [resp[28], resp[29], resp[30], resp[31]];
        let oct = match from.ip() {
            IpAddr::V4(v) => v.octets(),
            _ => unreachable!(),
        };
        assert_eq!(xaddr[0], oct[0] ^ 0x21);
        assert_eq!(xaddr[3], oct[3] ^ 0x42);
    }

    #[test]
    fn builds_xor_mapped_response_v6() {
        let from: SocketAddr = "[240e:3b4:1234::7]:51234".parse().unwrap();
        let txid = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let req = binding_request(&txid);
        let resp = build_binding_response(&req, from).unwrap();
        assert_eq!(resp.len(), 44);
        assert_eq!(u16::from_be_bytes([resp[0], resp[1]]), BINDING_SUCCESS);
        assert_eq!(u16::from_be_bytes([resp[2], resp[3]]), 24);
        assert_eq!(resp[25], 0x02); // IPv6
        let xport = u16::from_be_bytes([resp[26], resp[27]]);
        assert_eq!(xport ^ (MAGIC_COOKIE >> 16) as u16, from.port());
        let mut mask = [0u8; 16];
        mask[0..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        mask[4..16].copy_from_slice(&txid);
        let mut decoded = [0u8; 16];
        for i in 0..16 {
            decoded[i] = resp[28 + i] ^ mask[i];
        }
        assert_eq!(IpAddr::V6(std::net::Ipv6Addr::from(decoded)), from.ip());
    }

    #[test]
    fn tcp_stun_responder_answers_binding_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let gc = Arc::new(AtomicU64::new(0));
        let gr = Arc::new(AtomicU64::new(0));
        let per_ip: Arc<Mutex<HashMap<IpAddr, TokenBucket>>> = Arc::new(Mutex::new(HashMap::new()));
        spawn_tcp_responder(listener, gc, gr, per_ip);

        let mut client = TcpStream::connect(addr).unwrap();
        let local_port = client.local_addr().unwrap().port();
        let txid = [42u8; 12];
        client.write_all(&binding_request(&txid)).unwrap();
        let mut resp = [0u8; 32];
        client.read_exact(&mut resp).unwrap();
        assert_eq!(u16::from_be_bytes([resp[0], resp[1]]), BINDING_SUCCESS);
        assert_eq!(&resp[8..20], &txid);
        let xport = u16::from_be_bytes([resp[26], resp[27]]);
        assert_eq!(xport ^ (MAGIC_COOKIE >> 16) as u16, local_port);
    }

    #[test]
    fn rejects_non_binding_and_bad_cookie() {
        let from: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let mut req = binding_request(&[0u8; 12]);
        req[1] = 0x03; // some other method (0x0003 Allocate)
        assert!(build_binding_response(&req, from).is_none());
        let mut req = binding_request(&[0u8; 12]);
        req[4] = 0xFF; // broken magic cookie
        assert!(build_binding_response(&req, from).is_none());
        assert!(build_binding_response(&req[..10], from).is_none());
    }

    /// issue #16 B2 §5.2: the length field (bytes 2..4) counts the bytes after
    /// the 20-byte header. A datagram shorter than its declared message is
    /// truncated or malformed — e.g. an oversized datagram clipped to the
    /// receive buffer — and must not be answered.
    #[test]
    fn rejects_a_datagram_shorter_than_its_declared_message() {
        let from: SocketAddr = "127.0.0.1:1".parse().unwrap();
        // The header claims 4 attribute bytes; none arrived.
        let mut truncated = binding_request(&[0u8; 12]);
        truncated[2..4].copy_from_slice(&4u16.to_be_bytes());
        assert!(
            build_binding_response(&truncated, from).is_none(),
            "a request that declares more message than it carries must be dropped"
        );

        // Declared length matching the datagram: answered.
        let mut full = truncated.clone();
        full.extend_from_slice(&[0, 0, 0, 0]);
        assert!(build_binding_response(&full, from).is_some());

        // Trailing bytes past the declared message are tolerated (a transport
        // may pad); they are never parsed.
        let mut padded = full.clone();
        padded.extend_from_slice(&[0xAA; 3]);
        assert!(build_binding_response(&padded, from).is_some());

        // Beyond the packet cap: dropped.
        let mut oversized = full.clone();
        oversized.resize(MAX_PACKET + 1, 0);
        assert!(build_binding_response(&oversized, from).is_none());
    }

    #[test]
    fn per_ip_gate_rejects_before_the_shared_global_budget() {
        let gc = Arc::new(AtomicU64::new(0));
        let gr = Arc::new(AtomicU64::new(0));
        let per_ip: Arc<Mutex<HashMap<IpAddr, TokenBucket>>> = Arc::new(Mutex::new(HashMap::new()));
        let flood: IpAddr = "198.51.100.9".parse().unwrap();
        for _ in 0..PER_IP_BURST {
            assert!(allow(&gc, &gr, &per_ip, flood));
        }
        assert!(!allow(&gc, &gr, &per_ip, flood));
        assert!(!allow(&gc, &gr, &per_ip, flood));
        let other: IpAddr = "198.51.100.10".parse().unwrap();
        assert!(allow(&gc, &gr, &per_ip, other));
        assert_eq!(gc.load(Ordering::Relaxed), PER_IP_BURST + 1);
    }

    #[test]
    fn canonicalizes_ipv4_mapped_ipv6_source_as_ipv4_xor_mapped() {
        let mapped_ip = std::net::Ipv4Addr::new(203, 0, 113, 42).to_ipv6_mapped();
        let from = SocketAddr::new(IpAddr::V6(mapped_ip), 54321);
        let req = binding_request(&[3u8; 12]);
        let resp = build_binding_response(&req, from).unwrap();
        assert_eq!(resp.len(), 32);
        assert_eq!(resp[25], 0x01, "IPv4-mapped IPv6 must encode as family 0x01 IPv4");
    }
}
