//! The P2P endpoint: dual-transport Happy Eyeballs orchestrator racing
//! **Direct TCP** (TCP simultaneous open / IPv6 direct / LAN passive-active)
//! against **WebRTC UDP DataChannel** (`str0m` full ICE) (#208 + cellular
//! UDP-QoS adaptation).
//!
//! Both ends use this crate. Roles:
//! - **Answering** (omtc): full ICE controlled + Direct-TCP responder.
//! - **Controlling** (omtn viewer): full ICE controlling + sole transport
//!   decision authority (TCP vs UDP).
//!
//! Split-brain immunity (v1 peers):
//! - `Controlling` owns a single `AtomicBool` (`transport_decided`) shared
//!   between the TCP Confirm-accept path and the UDP grace promoter.
//! - If TCP wins the CAS, `Controlling` sends `CONFIRM_ACCEPT` on TCP and
//!   never sends `COMMIT_UDP_TAG` on UDP.
//! - If UDP wins the CAS, `Controlling` aborts TCP, never sends
//!   `CONFIRM_ACCEPT`, and emits `COMMIT_UDP_TAG` on the ordered UDP
//!   DataChannel before announcing `PathEvent::Open`.
//! - `Answering` never promotes UDP on a local timer when racing v1 — it
//!   commits to TCP upon receiving `CONFIRM_ACCEPT` or to UDP upon receiving
//!   `COMMIT_UDP_TAG`. Thus `omtn` and `omtc` can NEVER announce `Open` on
//!   different transports.
//! - Legacy peers (absent or non-v1 `tcp_proto`) skip TCP and `COMMIT_UDP_TAG`
//!   entirely and promote UDP immediately at `ChannelOpen`.

use crate::frag;
pub use crate::transport::{P2pError, PathEvent, Role, TransportKind};
use crate::net_probe::{self, HostDiscovery, NetworkKind};
use crate::path_probe::PathProbe;
pub use crate::path_probe::{ProbeObserver, ProbeSample};
use crate::signal::{self, SignalBlob};
use crate::tcp_punch::{self, EstablishedTcp, TcpListenerSet, TcpSendCmd};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::channel::{ChannelConfig, ChannelId};
use str0m::net::Receive;
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};

fn canonical_socket_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), addr.port()),
            None => addr,
        },
        IpAddr::V4(_) => addr,
    }
}

async fn bind_ipv6_stun_socket(stun: SocketAddr) -> Option<(UdpSocket, SocketAddr)> {
    // Ask the OS which source address reaches this specific STUN server.
    // The ICE socket stays unconnected so it can receive from other peers.
    let route = UdpSocket::bind("[::]:0").await.ok()?;
    route.connect(stun).await.ok()?;
    let mut local = route.local_addr().ok()?;
    local.set_port(0);
    let socket = UdpSocket::bind(local).await.ok()?;
    let address = socket.local_addr().ok()?;
    Some((socket, address))
}

/// `host:port` or bare `ip:port` → SocketAddr. Hostnames resolve via the
/// system resolver, preferring IPv4 (to match our IPv4 STUN gather sockets,
/// since global IPv6 hosts already traverse zero-NAT directly) and
/// canonicalizing IPv4-mapped IPv6 results.
pub async fn resolve_stun_addr(raw: &str) -> Result<SocketAddr, String> {
    if let Ok(a) = raw.parse::<SocketAddr>() {
        return Ok(canonical_socket_addr(a));
    }
    let owned = raw.to_string();
    match tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        owned.to_socket_addrs().map(|it| it.collect::<Vec<_>>())
    })
    .await
    {
        Ok(Ok(addrs)) => {
            let mut canon: Vec<SocketAddr> = addrs.into_iter().map(canonical_socket_addr).collect();
            if let Some(v4) = canon.iter().find(|a| a.is_ipv4()).copied() {
                return Ok(v4);
            }
            canon
                .pop()
                .ok_or_else(|| format!("stun host {raw:?} resolved to no addresses"))
        }
        Ok(Err(e)) => Err(format!("stun addr {raw:?}: {e}")),
        Err(e) => Err(format!("stun resolver task: {e}")),
    }
}

/// Negotiated out-of-band SCTP stream id — both sides `create_data_channel`
/// with `negotiated: Some(1)`, so no DCEP OPEN exchange and the SIGNAL blobs
/// stay tiny (§4).
const CHANNEL_STREAM: u16 = 1;
/// Hard in-flight outbound byte budget enforced BEFORE queueing into either
/// UDP or Direct-TCP drivers (8 MiB).
const PENDING_CAP: usize = 8 * 1024 * 1024;
/// Hard byte cap on any UDP frames arriving during the pre-commit window;
/// overflow fails the attempt loudly instead of silently dropping ordered data.
const MAX_UDP_GRACE_BUFFER_BYTES: usize = 4 * 1024 * 1024;
/// Hard leak guard: if neither transport opens by this deadline the attempt
/// fails. The orchestration layers own the shorter user-facing budgets.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// Retry cadence while SCTP rejects writes.
const WRITE_RETRY: Duration = Duration::from_millis(20);
/// Driver timer floor when str0m asks for nothing sooner.
const WAKE_FLOOR: Duration = Duration::from_millis(500);

/// Happy-Eyeballs grace window held by `Controlling` after UDP opens while
/// Direct TCP is still punching: longer when cellular is involved (avoid
/// carrier UDP QoS policing).
const TCP_GRACE_CELLULAR: Duration = Duration::from_millis(1200);
const TCP_GRACE_DEFAULT: Duration = Duration::from_millis(250);

/// In-band UDP health-probe cadence (used only when peer advertises v1).
const UDP_PROBE_ACTIVE: Duration = Duration::from_millis(2500);
const UDP_PROBE_IDLE: Duration = Duration::from_secs(10);
const UDP_IDLE_THRESHOLD: Duration = Duration::from_secs(15);
const UDP_PROBE_TIMEOUT: Duration = Duration::from_millis(4500);
const CELLULAR_UDP_HIGH_RTT_MS: u64 = 1500;
const CELLULAR_UDP_HIGH_RTT_STREAK: u8 = 3;

const TRANSPORT_NONE: u8 = 0;
const TRANSPORT_UDP: u8 = 1;
const TRANSPORT_TCP: u8 = 2;

#[derive(Debug, Clone, Default)]
pub struct EndpointConfig {
    /// Primary STUN `host:port` for server-reflexive gathering. `None` = host
    /// candidates only (same-LAN, IPv6, and direct-public cases still work).
    pub stun_server: Option<SocketAddr>,
    /// Optional secondary STUN server (typically the other IP address family,
    /// e.g. IPv6 alongside IPv4) gathered concurrently so dual-stack hosts
    /// collect both IPv4 and IPv6 srflx candidates independently of DERP TCP winner.
    pub extra_stun_server: Option<SocketAddr>,
}

struct AbortVecOnDrop(Vec<tokio::task::AbortHandle>);
impl Drop for AbortVecOnDrop {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            h.abort();
        }
    }
}

struct AbortOneOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOneOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum Cmd {
    Send(Vec<u8>, OwnedSemaphorePermit, oneshot::Sender<Result<(), P2pError>>),
    ApplyRemote(SignalBlob, oneshot::Sender<Result<(), P2pError>>),
    Close,
}

/// Cloneable handle; the driver tolerates multiple holders (drop all to
/// close implicitly, or call `close` explicitly).
#[derive(Debug, Clone)]
pub struct Endpoint {
    cmd_tx: mpsc::Sender<Cmd>,
    tx_budget: Arc<Semaphore>,
    shutdown_tx: watch::Sender<bool>,
    handover_tx: watch::Sender<()>,
    transport: Arc<AtomicU8>,
    /// Local handshake material to send to the peer inside the first
    /// TYPE_P2P_SIGNAL of this attempt.
    pub local_blob: SignalBlob,
}

impl Endpoint {
    /// Bind UDP sockets + reusable TCP listeners, discover local IPv4/IPv6
    /// interfaces, run parallel UDP/TCP STUN gathering, and spawn the
    /// dual-transport orchestrator.
    pub async fn new(role: Role, cfg: EndpointConfig) -> Result<(Endpoint, PathHandle), P2pError> {
        Self::new_with_probe_observer(role, cfg, None).await
    }

    pub async fn new_with_probe_observer(
        role: Role,
        cfg: EndpointConfig,
        probe_observer: Option<ProbeObserver>,
    ) -> Result<(Endpoint, PathHandle), P2pError> {
        let discovery = net_probe::discover_hosts().await;
        let primary_udp = UdpSocket::bind("0.0.0.0:0").await?;
        let primary_port = primary_udp.local_addr()?.port();
        // Label the wildcard socket with the kernel's actual default-route IPv4
        // (matching egress & STUN base even behind a VPN TUN), while binding
        // separate per-NIC sockets for physical LAN addresses below.
        let primary_local_ip = discovery.routed_v4.unwrap_or(discovery.primary_v4);
        let primary_host = SocketAddr::new(IpAddr::V4(primary_local_ip), primary_port);

        // Bind up to 3 additional per-interface IPv4 UDP sockets so multi-NIC
        // hosts (LAN + WiFi behind VPN TUN + mesh) expose real host candidates
        // with exact local destination matching (issue #15 F9).
        let mut extra_udps: Vec<(UdpSocket, SocketAddr)> = Vec::new();
        for &ip4 in &discovery.host_v4 {
            if ip4 == primary_local_ip {
                continue;
            }
            if extra_udps.len() >= 3 {
                break;
            }
            if let Ok(sock) = UdpSocket::bind(SocketAddr::new(IpAddr::V4(ip4), 0)).await {
                if let Ok(addr) = sock.local_addr() {
                    extra_udps.push((sock, addr));
                }
            }
        }

        // IPv4 + IPv6 TCP listeners for Direct TCP / simultaneous open.
        let tcp_listeners = TcpListenerSet::bind();

        // Run same-family STUN on the socket used for subsequent ICE checks.
        // Support dual-stack gathering (IPv4 + IPv6) independently of whichever
        // address family won the signaling/DERP TCP connection.
        let mut stun_v4 = None;
        let mut stun_v6 = None;
        for s in [cfg.stun_server, cfg.extra_stun_server].into_iter().flatten() {
            let s = canonical_socket_addr(s);
            if s.is_ipv4() && stun_v4.is_none() {
                stun_v4 = Some(s);
            } else if s.is_ipv6() && stun_v6.is_none() {
                stun_v6 = Some(s);
            }
        }
        let v4_fut = async {
            let Some(stun) = stun_v4 else {
                return (None, None);
            };
            let tcp_fut = async {
                let port = tcp_listeners.v4_reusable_port()?;
                let local_bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
                crate::stun_client::query_tcp_mapped_address(local_bind, stun).await
            };
            let (mapped, tcp) = tokio::join!(
                crate::stun_client::query_mapped_address(&primary_udp, stun),
                tcp_fut
            );
            (mapped.map(|addr| (addr, primary_host)), tcp)
        };
        let v6_fut = async {
            let stun = stun_v6?;
            let (socket, base) = bind_ipv6_stun_socket(stun).await?;
            let mapped = crate::stun_client::query_mapped_address(&socket, stun).await;
            Some((socket, base, mapped))
        };
        let ((udp_srflx_v4, tcp_srflx), v6_res) = tokio::join!(v4_fut, v6_fut);
        let mut udp_srflx_list = Vec::with_capacity(2);
        if let Some(pair) = udp_srflx_v4 {
            udp_srflx_list.push(pair);
        }
        if let Some((socket, base, mapped)) = v6_res {
            extra_udps.push((socket, base));
            if let Some(addr) = mapped {
                udp_srflx_list.push((addr, base));
            }
        }

        let tcp_candidates = tcp_listeners.build_candidates(&discovery, tcp_srflx);
        let (mut rtc, local_blob) = build_rtc(
            role,
            primary_host,
            &extra_udps,
            &udp_srflx_list,
            &discovery,
            tcp_candidates,
            &cfg,
        )?;
        let channel_id = rtc.direct_api().create_data_channel(channel_config());

        let transport = Arc::new(AtomicU8::new(TRANSPORT_NONE));
        let tx_budget = Arc::new(Semaphore::new(PENDING_CAP));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (handover_tx, handover_rx) = watch::channel(());
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>(256);
        let (event_tx, event_rx) = mpsc::channel::<PathEvent>(1024);

        let mut udp_sockets: Vec<(UdpSocket, SocketAddr)> = Vec::with_capacity(1 + extra_udps.len());
        udp_sockets.push((primary_udp, primary_host));
        udp_sockets.extend(extra_udps);

        tokio::spawn(drive_orchestrator(
            role,
            discovery.net_kind,
            local_blob.clone(),
            rtc,
            udp_sockets,
            channel_id,
            tcp_listeners,
            transport.clone(),
            shutdown_tx.clone(),
            shutdown_rx,
            handover_rx,
            cmd_rx,
            event_tx,
            probe_observer,
        ));
        Ok((
            Endpoint {
                cmd_tx,
                tx_budget,
                shutdown_tx,
                handover_tx,
                transport,
                local_blob,
            },
            PathHandle { event_rx },
        ))
    }

    /// The winning transport once `PathEvent::Open` has been emitted (`None`
    /// while still negotiating).
    pub fn active_transport(&self) -> Option<TransportKind> {
        match self.transport.load(Ordering::Acquire) {
            TRANSPORT_UDP => Some(TransportKind::Udp),
            TRANSPORT_TCP => Some(TransportKind::Tcp),
            _ => None,
        }
    }

    /// Wake the winning path's existing health mechanism after a route change.
    pub fn check_path_after_handover(&self) {
        if self.active_transport().is_some() {
            self.handover_tx.send_replace(());
        }
    }

    /// Apply the peer's blob (ICE creds + DTLS fingerprint + UDP/TCP candidates)
    /// and start the dual-transport race. Once per attempt.
    pub async fn apply_remote(&self, blob: SignalBlob) -> Result<(), P2pError> {
        signal::blob_candidates(&blob)?;
        signal::blob_tcp_candidates(&blob)?;
        if *self.shutdown_tx.borrow() {
            return Err(P2pError::TaskGone);
        }
        let (tx, rx) = oneshot::channel();
        let mut sd = self.shutdown_tx.subscribe();
        tokio::select! {
            res = self.cmd_tx.send(Cmd::ApplyRemote(blob, tx)) => {
                if res.is_err() {
                    return Err(P2pError::TaskGone);
                }
            }
            _ = sd.changed() => {
                return Err(P2pError::TaskGone);
            }
        }
        rx.await.map_err(|_| P2pError::TaskGone)?
    }

    /// Send one omt frame (the same ciphertext bytes that would go on WS).
    /// Validates size and acquires real byte-budget permits BEFORE enqueueing
    /// so queued frames can never exceed the 8 MiB backlog cap.
    pub async fn send_frame(&self, frame: Vec<u8>) -> Result<(), P2pError> {
        if frame.is_empty() {
            return Err(P2pError::Failed("empty frame".into()));
        }
        if frame.len() > frag::MAX_FRAME {
            return Err(P2pError::Failed(format!(
                "frame exceeds max size ({} > {})",
                frame.len(),
                frag::MAX_FRAME
            )));
        }
        if *self.shutdown_tx.borrow() {
            return Err(P2pError::TaskGone);
        }
        let permit = self
            .tx_budget
            .clone()
            .try_acquire_many_owned(frame.len() as u32)
            .map_err(|_| P2pError::Backlogged(frame.len()))?;
        let (tx, rx) = oneshot::channel();
        let mut sd = self.shutdown_tx.subscribe();
        tokio::select! {
            res = self.cmd_tx.send(Cmd::Send(frame, permit, tx)) => {
                if res.is_err() {
                    return Err(P2pError::TaskGone);
                }
            }
            _ = sd.changed() => {
                return Err(P2pError::TaskGone);
            }
        }
        rx.await.map_err(|_| P2pError::TaskGone)?
    }

    /// Signal teardown immediately — never blocks even if command/event queues
    /// are completely full.
    pub async fn close(&self) {
        self.shutdown_tx.send_replace(true);
        let _ = self.cmd_tx.try_send(Cmd::Close);
    }
}

/// Event receiver side of the driver.
#[derive(Debug)]
pub struct PathHandle {
    event_rx: mpsc::Receiver<PathEvent>,
}

impl PathHandle {
    pub async fn next(&mut self) -> Option<PathEvent> {
        self.event_rx.recv().await
    }
}

fn channel_config() -> ChannelConfig {
    ChannelConfig {
        negotiated: Some(CHANNEL_STREAM),
        label: "omt".into(),
        ordered: true,
        ..Default::default()
    }
}

fn build_rtc(
    role: Role,
    primary_host: SocketAddr,
    extra_udps: &[(UdpSocket, SocketAddr)],
    udp_srflx_list: &[(SocketAddr, SocketAddr)],
    discovery: &HostDiscovery,
    tcp_candidates: Vec<String>,
    cfg: &EndpointConfig,
) -> Result<(Rtc, SignalBlob), P2pError> {
    let config = RtcConfig::new();
    // Both sides run FULL ICE agents (device is controlled).
    let mut rtc = config.build(Instant::now());

    let mut candidates = vec![Candidate::host(primary_host, "udp")
        .map_err(|e| P2pError::Failed(format!("host candidate: {}", e)))?];

    let max_hosts = 8usize.saturating_sub(udp_srflx_list.len().min(2));
    for (_, addr) in extra_udps {
        if candidates.len() >= max_hosts {
            break; // reserve slots for srflx
        }
        if let Ok(c) = Candidate::host(*addr, "udp") {
            candidates.push(c);
        }
    }

    for &(mapped, base) in udp_srflx_list {
        if candidates.len() >= 8 {
            break;
        }
        if mapped != primary_host && !extra_udps.iter().any(|(_, a)| *a == mapped) {
            if let Ok(c) = Candidate::server_reflexive(mapped, base, "udp") {
                candidates.push(c);
            }
        } else {
            tracing::debug!("p2p srflx equals host candidate (same-host STUN) — skipping");
        }
    }

    let mut accepted_candidates = Vec::with_capacity(candidates.len());
    for c in candidates {
        if rtc.add_local_candidate(c.clone()).is_some() {
            accepted_candidates.push(c);
        } else {
            tracing::debug!("p2p local candidate skipped by str0m: {c}");
        }
    }
    if accepted_candidates.is_empty() {
        return Err(P2pError::Failed("no local UDP candidate accepted".into()));
    }

    let mut d = rtc.direct_api();
    d.set_ice_controlling(role == Role::Controlling);
    let creds = d.local_ice_credentials();
    let blob = SignalBlob {
        ufrag: creds.ufrag,
        pwd: creds.pass,
        fingerprint: d.local_dtls_fingerprint().to_string(),
        candidates: accepted_candidates.iter().map(|c| c.to_string()).collect(),
        stun_hint: cfg.stun_server.map(|a| a.to_string()),
        downlink_acked: None,
        downlink_3b: None,
        downlink_base: None,
        switch_dwell_ms: None,
        switch_dwell_ack_ms: None,
        tcp_candidates,
        tcp_proto: Some(signal::DIRECT_TCP_PROTO_V1),
        net_kind: Some(discovery.net_kind.as_str().to_string()),
    };
    Ok((rtc, blob))
}

enum UdpCmd {
    ApplyRemote(Box<SignalBlob>, bool, bool, oneshot::Sender<Result<(), P2pError>>),
    CommitUdp,
    Send(Vec<u8>, OwnedSemaphorePermit, oneshot::Sender<Result<(), P2pError>>),
    Close,
}

enum UdpEvent {
    Opened,
    Committed,
    Frame(Vec<u8>),
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
async fn drive_orchestrator(
    role: Role,
    local_net_kind: NetworkKind,
    local_blob: SignalBlob,
    rtc: Rtc,
    udp_sockets: Vec<(UdpSocket, SocketAddr)>,
    channel_id: ChannelId,
    tcp_listeners: TcpListenerSet,
    transport_slot: Arc<AtomicU8>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    handover_rx: watch::Receiver<()>,
    mut cmd_rx: mpsc::Receiver<Cmd>,
    event_tx: mpsc::Sender<PathEvent>,
    probe_observer: Option<ProbeObserver>,
) {
    let started = Instant::now();
    let (udp_cmd_tx, udp_cmd_rx) = mpsc::channel::<UdpCmd>(256);
    let (udp_ev_tx, mut udp_ev_rx) = mpsc::channel::<UdpEvent>(256);
    let (udp_sd_tx, udp_sd_rx) = watch::channel(false);
    let udp_task = tokio::spawn(drive_udp(
        rtc,
        udp_sockets,
        channel_id,
        role,
        udp_cmd_rx,
        udp_ev_tx,
        udp_sd_rx,
        handover_rx.clone(),
        probe_observer.clone(),
    ));
    let mut udp_guard = Some(AbortOneOnDrop(udp_task.abort_handle()));

    let mut tcp_listeners = Some(tcp_listeners);
    let mut tcp_punch_rx: Option<oneshot::Receiver<Option<EstablishedTcp>>> = None;
    let mut tcp_punch_guard: Option<AbortOneOnDrop> = None;
    // Shared mutual-exclusion flag between TCP Confirm-accept and UDP promotion
    // (on Controlling) so TCP and UDP can NEVER both win on opposite peers.
    let transport_decided = Arc::new(AtomicBool::new(false));

    let mut remote_applied = false;
    let mut peer_v1 = false;
    let mut prefer_tcp = local_net_kind.is_cellular();
    let mut udp_failed: Option<String> = None;
    let mut udp_opened_waiting = false;
    let mut udp_hold_deadline: Option<Instant> = None;
    let mut buffered_udp_frames: VecDeque<Vec<u8>> = VecDeque::new();
    let mut buffered_udp_bytes: usize = 0;

    enum Winner {
        Udp,
        Tcp(mpsc::Sender<TcpSendCmd>, mpsc::Receiver<PathEvent>, AbortOneOnDrop),
    }

    async fn wait_opt(deadline: Option<Instant>) {
        match deadline {
            Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
            None => std::future::pending::<()>().await,
        }
    }

    async fn recv_tcp_punch(
        rx: &mut Option<oneshot::Receiver<Option<EstablishedTcp>>>,
    ) -> Option<EstablishedTcp> {
        match rx {
            Some(r) => r.await.ok().flatten(),
            None => std::future::pending::<Option<EstablishedTcp>>().await,
        }
    }

    // ── Phase 1: Negotiate & race TCP vs UDP until ONE agreed winner opens ──
    let connect_deadline = started + CONNECT_TIMEOUT;
    let winner: Result<Winner, Option<String>> = loop {
        if *shutdown_rx.borrow() {
            break Err(None);
        }
        if Instant::now() >= connect_deadline {
            break Err(Some("connect timeout".into()));
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break Err(None);
                }
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(connect_deadline)) => {
                break Err(Some("connect timeout".into()));
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(Cmd::Send(_, _permit, done)) => {
                        let _ = done.send(Err(P2pError::NotOpen));
                    }
                    Some(Cmd::ApplyRemote(remote, done)) => {
                        if remote_applied {
                            let _ = done.send(Err(P2pError::Failed("remote already applied".into())));
                            continue;
                        }
                        remote_applied = true;
                        let remote_cellular = remote
                            .net_kind
                            .as_deref()
                            .is_some_and(|k| NetworkKind::from_hint(k).is_cellular());
                        prefer_tcp = local_net_kind.is_cellular() || remote_cellular;
                        // Exact v1 capability gate (never treat unknown versions as v1).
                        peer_v1 = remote.tcp_proto == Some(signal::DIRECT_TCP_PROTO_V1);

                        // Start Direct TCP punch in parallel when peer advertises v1.
                        if peer_v1 && !remote.tcp_candidates.is_empty() {
                            if let Some(listeners) = tcp_listeners.take() {
                                let (tx, rx) = oneshot::channel();
                                let lb = local_blob.clone();
                                let rb = remote.clone();
                                let decided = transport_decided.clone();
                                let h = tokio::spawn(async move {
                                    let est = tcp_punch::punch_and_connect(
                                        listeners, role, lb, rb, decided,
                                    )
                                    .await;
                                    let _ = tx.send(est);
                                });
                                tcp_punch_rx = Some(rx);
                                tcp_punch_guard = Some(AbortOneOnDrop(h.abort_handle()));
                            }
                        } else {
                            // Drop unused listeners promptly for legacy peers / empty TCP cands.
                            tcp_listeners = None;
                        }

                        // Always drive UDP ICE in parallel as fallback/co-racer.
                        let (utx, urx) = oneshot::channel();
                        if udp_cmd_tx
                            .send(UdpCmd::ApplyRemote(Box::new(remote), peer_v1, prefer_tcp, utx))
                            .await
                            .is_err()
                        {
                            let _ = done.send(Err(P2pError::TaskGone));
                        } else {
                            let res = urx.await.unwrap_or(Err(P2pError::TaskGone));
                            let _ = done.send(res);
                        }
                    }
                    Some(Cmd::Close) | None => break Err(None),
                }
            }
            tcp_res = recv_tcp_punch(&mut tcp_punch_rx) => {
                tcp_punch_rx = None;
                tcp_punch_guard = None;
                if let Some(est) = tcp_res {
                    tracing::info!(
                        peer = %est.peer_addr,
                        prefer_tcp,
                        "p2p Direct-TCP won transport race"
                    );
                    // Tear down UDP racer cleanly (AbortOnDrop kills all readers).
                    udp_sd_tx.send_replace(true);
                    let _ = udp_cmd_tx.try_send(UdpCmd::Close);
                    udp_guard = None;
                    let (t_cmd_tx, t_cmd_rx) = mpsc::channel::<TcpSendCmd>(256);
                    let (t_ev_tx, t_ev_rx) = mpsc::channel::<PathEvent>(256);
                    let h = tokio::spawn(tcp_punch::drive_established(
                        est,
                        t_cmd_rx,
                        t_ev_tx,
                        shutdown_rx.clone(),
                        handover_rx.clone(),
                        probe_observer.clone(),
                    ));
                    break Ok(Winner::Tcp(t_cmd_tx, t_ev_rx, AbortOneOnDrop(h.abort_handle())));
                } else {
                    // Direct TCP failed to punch.
                    if udp_opened_waiting {
                        if role == Role::Controlling && peer_v1 {
                            // Claim exclusive UDP decision before emitting COMMIT_UDP_TAG.
                            if transport_decided
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                tracing::info!("p2p Direct-TCP punch ended — Controlling committing UDP");
                                let _ = udp_cmd_tx.send(UdpCmd::CommitUdp).await;
                                break Ok(Winner::Udp);
                            }
                            // TCP had already claimed decision before failing mid-write:
                            // fail cleanly so we never split-brain against Answering.
                            break Err(Some("tcp commit failed after decision".into()));
                        } else if !peer_v1 {
                            break Ok(Winner::Udp);
                        }
                        // Answering + peer_v1: keep waiting for Controlling's COMMIT_UDP_TAG.
                    }
                    if let Some(err) = udp_failed.take() {
                        break Err(Some(err));
                    }
                }
            }
            ev = udp_ev_rx.recv(), if udp_failed.is_none() => {
                match ev {
                    Some(UdpEvent::Opened) => {
                        if !peer_v1 {
                            // Legacy peer: promote UDP immediately with zero control bytes.
                            break Ok(Winner::Udp);
                        }
                        match role {
                            Role::Controlling => {
                                if tcp_punch_rx.is_some() {
                                    // Hold briefly so Direct TCP can finish punching first.
                                    let grace = if prefer_tcp {
                                        TCP_GRACE_CELLULAR
                                    } else {
                                        TCP_GRACE_DEFAULT
                                    };
                                    udp_opened_waiting = true;
                                    udp_hold_deadline = Some(Instant::now() + grace);
                                    tracing::debug!(
                                        grace_ms = grace.as_millis() as u64,
                                        prefer_tcp,
                                        "p2p UDP opened on Controlling — holding for Direct-TCP"
                                    );
                                } else if transport_decided
                                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                    .is_ok()
                                {
                                    let _ = udp_cmd_tx.send(UdpCmd::CommitUdp).await;
                                    break Ok(Winner::Udp);
                                } else {
                                    break Err(Some("transport decision already taken".into()));
                                }
                            }
                            Role::Answering => {
                                // Answering NEVER promotes UDP on a local grace timer when
                                // racing v1: wait for Controlling's COMMIT_UDP_TAG on UDP
                                // or CONFIRM_ACCEPT on TCP.
                                udp_opened_waiting = true;
                                tracing::debug!("p2p UDP opened on Answering — awaiting Controlling commit");
                            }
                        }
                    }
                    Some(UdpEvent::Committed) => {
                        // Controlling explicitly committed UDP on the ordered SCTP stream!
                        if role == Role::Answering
                            && peer_v1
                            && transport_decided
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                        {
                            tracing::info!("p2p Answering received COMMIT_UDP from Controlling");
                            tcp_punch_guard = None;
                            break Ok(Winner::Udp);
                        }
                    }
                    Some(UdpEvent::Frame(f)) => {
                        if udp_opened_waiting {
                            if buffered_udp_bytes.saturating_add(f.len()) > MAX_UDP_GRACE_BUFFER_BYTES {
                                break Err(Some("udp grace buffer overflow".into()));
                            }
                            buffered_udp_bytes += f.len();
                            buffered_udp_frames.push_back(f);
                        }
                    }
                    Some(UdpEvent::Failed(reason)) => {
                        udp_opened_waiting = false;
                        udp_hold_deadline = None;
                        buffered_udp_frames.clear();
                        buffered_udp_bytes = 0;
                        if tcp_punch_rx.is_some() {
                            tracing::debug!("p2p UDP failed during race ({reason}) — waiting on Direct-TCP");
                            udp_failed = Some(reason);
                        } else {
                            break Err(Some(reason));
                        }
                    }
                    None => {
                        udp_opened_waiting = false;
                        udp_hold_deadline = None;
                        buffered_udp_frames.clear();
                        buffered_udp_bytes = 0;
                        if tcp_punch_rx.is_some() {
                            udp_failed = Some("udp driver exited".into());
                        } else {
                            break Err(Some("udp driver exited".into()));
                        }
                    }
                }
            }
            _ = wait_opt(udp_hold_deadline) => {
                udp_hold_deadline = None;
                if role == Role::Controlling && udp_opened_waiting {
                    if transport_decided
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        tracing::info!(prefer_tcp, "p2p Direct-TCP grace elapsed — Controlling committing UDP");
                        tcp_punch_guard = None;
                        if peer_v1 {
                            let _ = udp_cmd_tx.send(UdpCmd::CommitUdp).await;
                        }
                        break Ok(Winner::Udp);
                    }
                    // CAS failed ⇒ TCP JUST claimed `transport_decided`! Keep waiting
                    // on `tcp_punch_rx` so we commit TCP in lockstep with Answering.
                    tracing::debug!("p2p UDP grace elapsed after TCP claimed decision — awaiting TCP");
                }
            }
        }
    };

    // Abort any leftover TCP punch task immediately.
    drop(tcp_punch_guard);

    let winner = match winner {
        Ok(w) => w,
        Err(Some(reason)) => {
            udp_sd_tx.send_replace(true);
            let _ = udp_cmd_tx.try_send(UdpCmd::Close);
            drop(udp_guard);
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                event_tx.send(PathEvent::Failed(reason)),
            )
            .await;
            return;
        }
        Err(None) => {
            udp_sd_tx.send_replace(true);
            let _ = udp_cmd_tx.try_send(UdpCmd::Close);
            drop(udp_guard);
            return;
        }
    };

    // ── Phase 2: Announce Open and proxy with independent forwarders (zero deadlock) ──
    match winner {
        Winner::Udp => {
            transport_slot.store(TRANSPORT_UDP, Ordering::Release);
            let open_ok = tokio::select! {
                res = event_tx.send(PathEvent::Open) => res.is_ok(),
                _ = shutdown_rx.changed() => false,
            };
            if !open_ok {
                udp_sd_tx.send_replace(true);
                let _ = udp_cmd_tx.try_send(UdpCmd::Close);
                drop(udp_guard);
                return;
            }
            for f in buffered_udp_frames.drain(..) {
                let sent = tokio::select! {
                    res = event_tx.send(PathEvent::Frame(f)) => res.is_ok(),
                    _ = shutdown_rx.changed() => false,
                };
                if !sent {
                    udp_sd_tx.send_replace(true);
                    let _ = udp_cmd_tx.try_send(UdpCmd::Close);
                    drop(udp_guard);
                    return;
                }
            }

            let sd_tx_cmd = shutdown_tx.clone();
            let mut sd_rx_cmd = shutdown_rx.clone();
            let udp_sd_cmd = udp_sd_tx.clone();
            let udp_cmd_tx_f = udp_cmd_tx.clone();
            let cmd_fwd = tokio::spawn(async move {
                loop {
                    if *sd_rx_cmd.borrow() {
                        break;
                    }
                    let cmd = tokio::select! {
                        c = cmd_rx.recv() => c,
                        _ = sd_rx_cmd.changed() => None,
                    };
                    match cmd {
                        Some(Cmd::Send(frame, permit, done)) => {
                            let ok = tokio::select! {
                                res = udp_cmd_tx_f.send(UdpCmd::Send(frame, permit, done)) => res.is_ok(),
                                _ = sd_rx_cmd.changed() => false,
                            };
                            if !ok {
                                break;
                            }
                        }
                        Some(Cmd::ApplyRemote(_, done)) => {
                            let _ = done.send(Err(P2pError::Failed("remote already applied".into())));
                        }
                        Some(Cmd::Close) | None => break,
                    }
                }
                sd_tx_cmd.send_replace(true);
                udp_sd_cmd.send_replace(true);
                let _ = udp_cmd_tx_f.try_send(UdpCmd::Close);
            });

            let sd_tx_ev = shutdown_tx.clone();
            let mut sd_rx_ev = shutdown_rx.clone();
            let udp_sd_ev = udp_sd_tx.clone();
            let ev_fwd = tokio::spawn(async move {
                loop {
                    if *sd_rx_ev.borrow() {
                        break;
                    }
                    let ev = tokio::select! {
                        e = udp_ev_rx.recv() => e,
                        _ = sd_rx_ev.changed() => None,
                    };
                    match ev {
                        Some(UdpEvent::Frame(f)) => {
                            let ok = tokio::select! {
                                res = event_tx.send(PathEvent::Frame(f)) => res.is_ok(),
                                _ = sd_rx_ev.changed() => false,
                            };
                            if !ok {
                                break;
                            }
                        }
                        Some(UdpEvent::Failed(reason)) => {
                            let _ = tokio::time::timeout(
                                Duration::from_millis(500),
                                event_tx.send(PathEvent::Failed(reason)),
                            )
                            .await;
                            break;
                        }
                        Some(UdpEvent::Opened | UdpEvent::Committed) => {}
                        None => break,
                    }
                }
                sd_tx_ev.send_replace(true);
                udp_sd_ev.send_replace(true);
            });

            let _fwd_guard = AbortVecOnDrop(vec![cmd_fwd.abort_handle(), ev_fwd.abort_handle()]);
            let _ = tokio::join!(cmd_fwd, ev_fwd);
            udp_sd_tx.send_replace(true);
            drop(udp_guard);
        }
        Winner::Tcp(tcp_cmd_tx, mut tcp_ev_rx, tcp_guard) => {
            transport_slot.store(TRANSPORT_TCP, Ordering::Release);
            let open_ok = tokio::select! {
                res = event_tx.send(PathEvent::Open) => res.is_ok(),
                _ = shutdown_rx.changed() => false,
            };
            if !open_ok {
                shutdown_tx.send_replace(true);
                let _ = tcp_cmd_tx.try_send(TcpSendCmd::Close);
                drop(tcp_guard);
                return;
            }

            let sd_tx_cmd = shutdown_tx.clone();
            let mut sd_rx_cmd = shutdown_rx.clone();
            let tcp_cmd_tx_f = tcp_cmd_tx.clone();
            let cmd_fwd = tokio::spawn(async move {
                loop {
                    if *sd_rx_cmd.borrow() {
                        break;
                    }
                    let cmd = tokio::select! {
                        c = cmd_rx.recv() => c,
                        _ = sd_rx_cmd.changed() => None,
                    };
                    match cmd {
                        Some(Cmd::Send(frame, permit, done)) => {
                            let ok = tokio::select! {
                                res = tcp_cmd_tx_f.send(TcpSendCmd::Frame(frame, permit, done)) => res.is_ok(),
                                _ = sd_rx_cmd.changed() => false,
                            };
                            if !ok {
                                break;
                            }
                        }
                        Some(Cmd::ApplyRemote(_, done)) => {
                            let _ = done.send(Err(P2pError::Failed("remote already applied".into())));
                        }
                        Some(Cmd::Close) | None => break,
                    }
                }
                sd_tx_cmd.send_replace(true);
                let _ = tcp_cmd_tx_f.try_send(TcpSendCmd::Close);
            });

            let sd_tx_ev = shutdown_tx.clone();
            let mut sd_rx_ev = shutdown_rx.clone();
            let ev_fwd = tokio::spawn(async move {
                loop {
                    if *sd_rx_ev.borrow() {
                        break;
                    }
                    let ev = tokio::select! {
                        e = tcp_ev_rx.recv() => e,
                        _ = sd_rx_ev.changed() => None,
                    };
                    match ev {
                        Some(PathEvent::Frame(f)) => {
                            let ok = tokio::select! {
                                res = event_tx.send(PathEvent::Frame(f)) => res.is_ok(),
                                _ = sd_rx_ev.changed() => false,
                            };
                            if !ok {
                                break;
                            }
                        }
                        Some(PathEvent::Failed(reason)) => {
                            let _ = tokio::time::timeout(
                                Duration::from_millis(500),
                                event_tx.send(PathEvent::Failed(reason)),
                            )
                            .await;
                            break;
                        }
                        Some(PathEvent::Open) => {}
                        None => break,
                    }
                }
                sd_tx_ev.send_replace(true);
            });

            let _fwd_guard = AbortVecOnDrop(vec![cmd_fwd.abort_handle(), ev_fwd.abort_handle()]);
            let _ = tokio::join!(cmd_fwd, ev_fwd);
            shutdown_tx.send_replace(true);
            drop(tcp_guard);
        }
    }
}

struct Pending {
    chunks: VecDeque<Vec<u8>>,
    _permit: OwnedSemaphorePermit,
    done: oneshot::Sender<Result<(), P2pError>>,
}

#[allow(clippy::too_many_arguments)]
async fn drive_udp(
    mut rtc: Rtc,
    udp_sockets: Vec<(UdpSocket, SocketAddr)>,
    channel_id: ChannelId,
    role: Role,
    mut cmd_rx: mpsc::Receiver<UdpCmd>,
    event_tx: mpsc::Sender<UdpEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut handover_rx: watch::Receiver<()>,
    probe_observer: Option<ProbeObserver>,
) {
    let started = Instant::now();
    let mut reasm = frag::Reassembler::default();
    let mut pending: VecDeque<Pending> = VecDeque::new();
    let mut next_frame_id: u32 = 1;
    let mut open_announced = false;
    let mut peer_v1 = false;
    let mut cellular_qos_guard = false;
    let mut next_wake: Option<Instant> = None;
    let mut flushed_this_round = false;

    // Active UDP health-probe & control state (only when peer_v1 == true).
    // `pending_pong` and `pending_commit_udp` persist across loop iterations
    // so SCTP backpressure never drops a Pong or COMMIT_UDP control message.
    let mut last_data_at = Instant::now();
    let mut last_ping_sent_at = Instant::now();
    let mut probe = PathProbe::with_observer(TransportKind::Udp, probe_observer);
    let mut pending_pong: Option<u64> = None;
    let mut pending_commit_udp = false;
    let mut next_probe_at = Instant::now() + UDP_PROBE_ACTIVE;
    let mut high_rtt_streak: u8 = 0;

    // Multiplex all bound UDP sockets into one bounded channel. Wrap every
    // reader handle in `AbortVecOnDrop` so cancelling `drive_udp` IMMEDIATELY
    // aborts every `recv_from` task and closes every `Arc<UdpSocket>`.
    let (pkt_tx, mut pkt_rx) = mpsc::channel::<(Vec<u8>, SocketAddr, SocketAddr)>(512);
    let mut tx_sockets: Vec<(Arc<UdpSocket>, SocketAddr)> = Vec::with_capacity(udp_sockets.len());
    let mut reader_aborts: Vec<tokio::task::AbortHandle> = Vec::with_capacity(udp_sockets.len());
    for (sock, local_addr) in udp_sockets {
        let sock = Arc::new(sock);
        tx_sockets.push((sock.clone(), local_addr));
        let tx = pkt_tx.clone();
        let h = tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            loop {
                match sock.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        if tx.send((buf[..n].to_vec(), from, local_addr)).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        tracing::debug!(local = %local_addr, "p2p udp socket recv error: {e}");
                        break;
                    }
                }
            }
        });
        reader_aborts.push(h.abort_handle());
    }
    let _readers_guard = AbortVecOnDrop(reader_aborts);
    drop(pkt_tx);

    let outcome: Result<(), String> = loop {
        if *shutdown_rx.borrow() {
            break Ok(());
        }
        let now = Instant::now();
        if !open_announced && started.elapsed() > CONNECT_TIMEOUT {
            break Err("connect timeout".into());
        }
        if let Err(e) = reasm.check_timeout(now) {
            break Err(e.to_string());
        }
        if open_announced && peer_v1 && probe.expired(now) {
            break Err("udp path probe timed out".into());
        }

        let mut wake = next_wake
            .filter(|t| *t > now)
            .unwrap_or_else(|| now + WAKE_FLOOR);
        if open_announced && peer_v1 {
            let probe_wake = probe.wake_at().unwrap_or(next_probe_at);
            wake = wake.min(probe_wake);
        }
        let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(wake));

        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break Ok(());
                }
            }
            Ok(()) = handover_rx.changed() => {
                if open_announced && peer_v1 {
                    probe.begin_handover(Instant::now());
                }
            }
            _ = std::future::ready(()), if flushed_this_round => {
                flushed_this_round = false;
                if let Err(e) = rtc.handle_input(Input::Timeout(Instant::now())) {
                    break Err(format!("timeout input: {}", e));
                }
            }
            pkt = pkt_rx.recv() => {
                let Some((bytes, from, local)) = pkt else {
                    break Err("udp socket readers exited".into());
                };
                let Ok(contents) = bytes.as_slice().try_into() else {
                    continue;
                };
                let input = Input::Receive(Instant::now(), Receive {
                    proto: str0m::net::Protocol::Udp,
                    source: from,
                    destination: local,
                    contents,
                });
                if let Err(e) = rtc.handle_input(input) {
                    break Err(format!("handle_input: {}", e));
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(UdpCmd::Send(frame, permit, done)) => {
                        if !open_announced {
                            let _ = done.send(Err(P2pError::NotOpen));
                            continue;
                        }
                        let id = next_frame_id;
                        next_frame_id = next_frame_id.wrapping_add(1);
                        match frag::fragment(&frame, id) {
                            Ok(chunks) => {
                                last_data_at = Instant::now();
                                pending.push_back(Pending {
                                    chunks: chunks.into(),
                                    _permit: permit,
                                    done,
                                });
                            }
                            Err(e) => {
                                let _ = done.send(Err(P2pError::Failed(e.to_string())));
                            }
                        }
                    }
                    Some(UdpCmd::CommitUdp) => {
                        if peer_v1 {
                            pending_commit_udp = true;
                        }
                    }
                    Some(UdpCmd::ApplyRemote(blob, v1, qos_guard, done)) => {
                        peer_v1 = v1;
                        cellular_qos_guard = qos_guard;
                        let res = apply_remote(&mut rtc, &blob, role);
                        let _ = done.send(res);
                    }
                    Some(UdpCmd::Close) | None => break Ok(()),
                }
            }
            _ = sleep => {
                let now = Instant::now();
                if let Err(e) = rtc.handle_input(Input::Timeout(now)) {
                    break Err(format!("timeout input: {}", e));
                }
                if open_announced && peer_v1 && probe.idle() {
                    if pending.is_empty() && !pending_commit_udp {
                        // A bulk transfer queued in SCTP can delay a routine probe.
                        let idle = now.duration_since(last_data_at) >= UDP_IDLE_THRESHOLD;
                        let interval = if idle { UDP_PROBE_IDLE } else { UDP_PROBE_ACTIVE };
                        if now.duration_since(last_ping_sent_at) >= interval {
                            if let Some(mut ch) = rtc.channel(channel_id) {
                                let token = probe.next_token();
                                if ch.write(true, &frag::encode_probe(false, token)).unwrap_or(false) {
                                    probe.sent(token, now, UDP_PROBE_TIMEOUT);
                                    last_ping_sent_at = now;
                                    flushed_this_round = true;
                                }
                            }
                        }
                        next_probe_at = now + interval;
                    } else {
                        next_probe_at = now + UDP_PROBE_ACTIVE;
                    }
                }
            }
        }

        // ── drain outputs (spike pattern: stop at Timeout) ──
        let mut fatal: Option<String> = None;
        let mut shutdown_hit = false;
        loop {
            match rtc.poll_output() {
                Ok(Output::Transmit(t)) => {
                    let sock = tx_sockets
                        .iter()
                        .find(|(_, addr)| *addr == t.source)
                        .map(|(s, _)| s)
                        .unwrap_or(&tx_sockets[0].0);
                    if let Err(e) = sock.send_to(&t.contents, t.destination).await {
                        tracing::debug!("p2p transmit error: {}", e);
                    }
                }
                Ok(Output::Event(ev)) => match ev {
                    Event::ChannelOpen(id, _label) if id == channel_id && !open_announced => {
                        open_announced = true;
                        last_data_at = Instant::now();
                        last_ping_sent_at = last_data_at;
                        next_probe_at = last_data_at + UDP_PROBE_ACTIVE;
                        let ok = tokio::select! {
                            res = event_tx.send(UdpEvent::Opened) => res.is_ok(),
                            _ = shutdown_rx.changed() => false,
                        };
                        if !ok {
                            shutdown_hit = true;
                            break;
                        }
                    }
                    Event::ChannelData(cd) => {
                        if peer_v1 && frag::is_commit_udp(&cd.data) {
                            let ok = tokio::select! {
                                res = event_tx.send(UdpEvent::Committed) => res.is_ok(),
                                _ = shutdown_rx.changed() => false,
                            };
                            if !ok {
                                shutdown_hit = true;
                                break;
                            }
                            continue;
                        }
                        if peer_v1 {
                            if let Some((is_pong, token)) = frag::decode_probe(&cd.data) {
                                let now = Instant::now();
                                if is_pong {
                                    if let Some((rtt, handover)) = probe.receive(token, now) {
                                        let rtt_ms = rtt.as_millis() as u64;
                                        tracing::trace!(rtt_ms, handover, "p2p udp pong");
                                        // A successful handover keeps the path; subsequent
                                        // routine samples still drive the existing QoS policy.
                                        if !handover && cellular_qos_guard && rtt_ms >= CELLULAR_UDP_HIGH_RTT_MS {
                                            high_rtt_streak = high_rtt_streak.saturating_add(1);
                                            if high_rtt_streak >= CELLULAR_UDP_HIGH_RTT_STREAK {
                                                fatal = Some(format!(
                                                    "udp cellular qos degraded (rtt {rtt_ms}ms x{high_rtt_streak})"
                                                ));
                                            }
                                        } else {
                                            high_rtt_streak = 0;
                                        }
                                    }
                                } else {
                                    // Record latest incoming ping token; retained across
                                    // backpressure until SCTP accepts the pong.
                                    pending_pong = Some(token);
                                }
                                continue;
                            }
                        }
                        last_data_at = Instant::now();
                        match reasm.feed(&cd.data) {
                            Ok(Some(frame)) => {
                                let ok = tokio::select! {
                                    res = event_tx.send(UdpEvent::Frame(frame)) => res.is_ok(),
                                    _ = shutdown_rx.changed() => false,
                                };
                                if !ok {
                                    shutdown_hit = true;
                                    break;
                                }
                            }
                            Ok(None) => {}
                            Err(e) => fatal = Some(e.to_string()),
                        }
                    }
                    Event::IceConnectionStateChange(str0m::IceConnectionState::Disconnected) => {
                        fatal = Some("ice disconnected (consent/pairs lost)".into());
                    }
                    Event::ChannelClose(id) if id == channel_id => {
                        fatal = Some("channel closed by peer".into());
                    }
                    _ => {}
                },
                Ok(Output::Timeout(due)) => {
                    next_wake = Some(due);
                    break;
                }
                Err(e) => fatal = Some(format!("poll_output: {}", e)),
            }
            if fatal.is_some() || shutdown_hit {
                break;
            }
        }
        if shutdown_hit {
            break Ok(());
        }
        if let Some(err) = fatal {
            break Err(err);
        }

        // ── flush control messages ahead of application data (retry on backpressure) ──
        let mut control_blocked = false;
        if pending_commit_udp && open_announced {
            if let Some(mut ch) = rtc.channel(channel_id) {
                let commit = frag::encode_commit_udp();
                match ch.write(true, &commit) {
                    Ok(true) => {
                        pending_commit_udp = false;
                        flushed_this_round = true;
                    }
                    Ok(false) => {
                        control_blocked = true;
                    }
                    Err(e) => break Err(format!("commit write: {e}")),
                }
            }
        }
        if !control_blocked && open_announced {
            if let Some(tok) = pending_pong {
                if let Some(mut ch) = rtc.channel(channel_id) {
                    let pong = frag::encode_probe(true, tok);
                    match ch.write(true, &pong) {
                        Ok(true) => {
                            pending_pong = None;
                            flushed_this_round = true;
                        }
                        Ok(false) => {
                            control_blocked = true;
                        }
                        Err(e) => break Err(format!("pong write: {e}")),
                    }
                }
            }
        }
        if !control_blocked && open_announced && probe.confirmation_due() {
            if let Some(mut ch) = rtc.channel(channel_id) {
                let token = probe.next_token();
                match ch.write(true, &frag::encode_probe(false, token)) {
                    Ok(true) => {
                        let now = Instant::now();
                        probe.sent(token, now, UDP_PROBE_TIMEOUT);
                        last_ping_sent_at = now;
                        next_probe_at = now + UDP_PROBE_ACTIVE;
                        flushed_this_round = true;
                    }
                    Ok(false) => control_blocked = true,
                    Err(e) => break Err(format!("path confirmation ping write: {e}")),
                }
            }
        }
        if control_blocked {
            let retry_at = Instant::now() + WRITE_RETRY;
            next_wake = Some(next_wake.filter(|t| *t < retry_at).unwrap_or(retry_at));
            continue;
        }

        // ── flush parked fragments while SCTP accepts ──
        let mut flush_fatal: Option<String> = None;
        while !pending.is_empty() {
            let mut sctp_full = false;
            let wrote_all;
            {
                let front = pending.front_mut().expect("non-empty");
                while !front.chunks.is_empty() {
                    let Some(mut ch) = rtc.channel(channel_id) else {
                        flush_fatal = Some("channel handle lost".into());
                        break;
                    };
                    match ch.write(true, &front.chunks[0]) {
                        Ok(true) => {
                            front.chunks.pop_front();
                            flushed_this_round = true;
                        }
                        Ok(false) => {
                            sctp_full = true;
                            break;
                        }
                        Err(e) => {
                            flush_fatal = Some(format!("channel write: {}", e));
                            break;
                        }
                    }
                }
                wrote_all = front.chunks.is_empty();
            }
            if flush_fatal.is_some() {
                break;
            }
            if wrote_all {
                let done = pending.pop_front().expect("non-empty");
                let _ = done.done.send(Ok(()));
            } else if sctp_full {
                let retry_at = Instant::now() + WRITE_RETRY;
                next_wake = Some(next_wake.filter(|t| *t < retry_at).unwrap_or(retry_at));
                break;
            } else {
                flush_fatal = Some("channel handle lost before open".into());
                break;
            }
        }
        if let Some(err) = flush_fatal {
            break Err(err);
        }
    };

    drop(_readers_guard);
    if let Err(reason) = outcome {
        tracing::debug!("p2p udp driver exit: {}", reason);
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            event_tx.send(UdpEvent::Failed(reason)),
        )
        .await;
    }
    for p in pending.drain(..) {
        let _ = p.done.send(Err(P2pError::TaskGone));
    }
}

fn apply_remote(rtc: &mut Rtc, blob: &SignalBlob, role: Role) -> Result<(), P2pError> {
    for c in signal::blob_candidates(blob)? {
        rtc.add_remote_candidate(c);
    }
    let mut d = rtc.direct_api();
    d.set_remote_ice_credentials(str0m::IceCreds {
        ufrag: blob.ufrag.clone(),
        pass: blob.pwd.clone(),
    });
    let fp: str0m::config::Fingerprint = blob
        .fingerprint
        .parse()
        .map_err(|e| P2pError::Failed(format!("fingerprint: {}", e)))?;
    d.set_remote_fingerprint(fp);
    d.start_dtls(role == Role::Controlling)
        .map_err(|e| P2pError::Failed(format!("start_dtls: {}", e)))?;
    d.start_sctp(role == Role::Controlling);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn await_open(handle: &mut PathHandle, who: &str) {
        match tokio::time::timeout(Duration::from_secs(10), handle.next()).await {
            Ok(Some(PathEvent::Open)) => {}
            Ok(Some(other)) => panic!("{who}: expected Open, got {other:?}"),
            Ok(None) => panic!("{who}: driver exited before Open"),
            Err(_) => panic!("{who}: timed out waiting for Open"),
        }
    }

    async fn next_frame(handle: &mut PathHandle, who: &str) -> Vec<u8> {
        match tokio::time::timeout(Duration::from_secs(10), handle.next()).await {
            Ok(Some(PathEvent::Frame(f))) => f,
            Ok(Some(other)) => panic!("{who}: expected Frame, got {other:?}"),
            Ok(None) => panic!("{who}: driver exited waiting for Frame"),
            Err(_) => panic!("{who}: timed out waiting for Frame"),
        }
    }

    #[tokio::test]
    async fn dual_transport_selects_tcp_on_loopback_and_transfers_frames() {
        let (viewer, mut vh) = Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer");
        let (device, mut dh) = Endpoint::new(Role::Answering, EndpointConfig::default())
            .await
            .expect("device");

        assert_eq!(viewer.local_blob.tcp_proto, Some(signal::DIRECT_TCP_PROTO_V1));
        assert!(!viewer.local_blob.tcp_candidates.is_empty());

        viewer.apply_remote(device.local_blob.clone()).await.unwrap();
        device.apply_remote(viewer.local_blob.clone()).await.unwrap();

        await_open(&mut vh, "viewer").await;
        await_open(&mut dh, "device").await;

        assert_eq!(viewer.active_transport(), Some(TransportKind::Tcp));
        assert_eq!(device.active_transport(), Some(TransportKind::Tcp));

        let payload: Vec<u8> = (0..128 * 1024).map(|i| (i % 251) as u8).collect();
        viewer.send_frame(payload.clone()).await.unwrap();
        assert_eq!(next_frame(&mut dh, "device").await, payload);

        let reply = b"tcp-direct-reply".to_vec();
        device.send_frame(reply.clone()).await.unwrap();
        assert_eq!(next_frame(&mut vh, "viewer").await, reply);

        viewer.close().await;
        device.close().await;
    }

    #[tokio::test]
    async fn mixed_version_new_controlling_and_legacy_answering_uses_udp_past_probe() {
        let (viewer, mut vh) = Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer");
        let (device, mut dh) = Endpoint::new(Role::Answering, EndpointConfig::default())
            .await
            .expect("device");

        // Legacy Answering: strip TCP fields only from device's blob (viewer keeps v1).
        let mut legacy_device_blob = device.local_blob.clone();
        legacy_device_blob.tcp_proto = None;
        legacy_device_blob.tcp_candidates.clear();
        // Legacy device ignores viewer's unknown fields (so strip them on device's view).
        let mut legacy_view_of_viewer = viewer.local_blob.clone();
        legacy_view_of_viewer.tcp_proto = None;
        legacy_view_of_viewer.tcp_candidates.clear();

        viewer.apply_remote(legacy_device_blob).await.unwrap();
        device.apply_remote(legacy_view_of_viewer).await.unwrap();

        await_open(&mut vh, "viewer").await;
        await_open(&mut dh, "device").await;

        assert_eq!(viewer.active_transport(), Some(TransportKind::Udp));
        assert_eq!(device.active_transport(), Some(TransportKind::Udp));

        // Wait past UDP_PROBE_ACTIVE (2.5s) to prove new side does NOT emit
        // 0x02 probe bytes that would kill a legacy peer's 0x01 reassembler.
        tokio::time::sleep(Duration::from_millis(2700)).await;
        viewer.send_frame(b"mixed-v1-to-legacy-ok".to_vec()).await.unwrap();
        assert_eq!(next_frame(&mut dh, "device").await, b"mixed-v1-to-legacy-ok");
        device.send_frame(b"legacy-to-v1-ok".to_vec()).await.unwrap();
        assert_eq!(next_frame(&mut vh, "viewer").await, b"legacy-to-v1-ok");

        viewer.close().await;
        device.close().await;
    }

    #[tokio::test]
    async fn unreachable_tcp_candidates_gracefully_promote_udp_in_lockstep() {
        let (viewer, mut vh) = Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer");
        let (device, mut dh) = Endpoint::new(Role::Answering, EndpointConfig::default())
            .await
            .expect("device");

        // Advertise TCP v1 capability with an unreachable closed TCP port so
        // Controlling commits UDP via COMMIT_UDP_TAG and Answering follows.
        let mut dev_blob = device.local_blob.clone();
        dev_blob.tcp_candidates = vec!["host:127.0.0.1:1".into()];
        let mut view_blob = viewer.local_blob.clone();
        view_blob.tcp_candidates = vec!["host:127.0.0.1:1".into()];

        viewer.apply_remote(dev_blob).await.unwrap();
        device.apply_remote(view_blob).await.unwrap();

        await_open(&mut vh, "viewer").await;
        await_open(&mut dh, "device").await;

        assert_eq!(viewer.active_transport(), Some(TransportKind::Udp));
        assert_eq!(device.active_transport(), Some(TransportKind::Udp));

        device
            .send_frame(b"udp-fallback-after-tcp-miss".to_vec())
            .await
            .unwrap();
        assert_eq!(
            next_frame(&mut vh, "viewer").await,
            b"udp-fallback-after-tcp-miss"
        );

        viewer.close().await;
        device.close().await;
    }

    #[tokio::test]
    async fn delayed_remote_across_grace_never_splits_transport() {
        // Regression test for P1-1: Answering applies remote first (TCP can't
        // dial yet), Controlling applies remote with unreachable TCP candidate
        // for Answering so UDP opens while TCP is still punching across the
        // grace window. Both sides MUST agree on the exact same transport!
        let (viewer, mut vh) = Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer");
        let (device, mut dh) = Endpoint::new(Role::Answering, EndpointConfig::default())
            .await
            .expect("device");

        // Simulate one-way TCP blackhole (discard port) so TCP lingers past
        // Controlling's 250ms default grace window while UDP opens immediately.
        let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bh_port = blackhole.local_addr().unwrap().port();
        // Accept connections and hold them silent without completing handshake.
        let bh_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = blackhole.accept().await {
                held.push(s);
            }
        });

        let mut dev_blob = device.local_blob.clone();
        dev_blob.tcp_candidates = vec![format!("host:127.0.0.1:{bh_port}")];
        let mut view_blob = viewer.local_blob.clone();
        view_blob.tcp_candidates = vec![format!("host:127.0.0.1:{bh_port}")];

        viewer.apply_remote(dev_blob).await.unwrap();
        device.apply_remote(view_blob).await.unwrap();

        await_open(&mut vh, "viewer").await;
        await_open(&mut dh, "device").await;

        assert_eq!(
            viewer.active_transport(),
            device.active_transport(),
            "Controlling and Answering must NEVER commit to different transports"
        );
        assert_eq!(viewer.active_transport(), Some(TransportKind::Udp));

        viewer.send_frame(b"agreed-udp-frame".to_vec()).await.unwrap();
        assert_eq!(next_frame(&mut dh, "device").await, b"agreed-udp-frame");
        device.send_frame(b"agreed-udp-reply".to_vec()).await.unwrap();
        assert_eq!(next_frame(&mut vh, "viewer").await, b"agreed-udp-reply");

        bh_task.abort();
        viewer.close().await;
        device.close().await;
    }

    #[tokio::test]
    async fn endpoint_sends_a_binding_request_to_ipv6_stun() {
        let Ok(stun) = UdpSocket::bind("[::1]:0").await else {
            return; // IPv6 can be disabled on the test host.
        };
        let address = stun.local_addr().unwrap();
        let creation = tokio::spawn(Endpoint::new(
            Role::Answering,
            EndpointConfig {
                stun_server: Some(address),
                ..Default::default()
            },
        ));
        let mut request = [0u8; 20];
        let (size, peer) = tokio::time::timeout(Duration::from_secs(4), stun.recv_from(&mut request))
            .await
            .expect("IPv6 STUN request")
            .unwrap();
        assert_eq!(size, 20);
        assert_eq!(peer.ip(), address.ip());
        assert_eq!(&request[..2], &[0, 1]);

        let mapped: std::net::Ipv6Addr = "2001:db8::124".parse().unwrap();
        let mut response = request;
        response[..4].copy_from_slice(&[1, 1, 0, 24]);
        let mut response = response.to_vec();
        response.extend([0, 0x20, 0, 20, 0, 2]);
        response.extend((peer.port() ^ 0x2112).to_be_bytes());
        response.extend(
            mapped
                .octets()
                .into_iter()
                .zip(&request[4..])
                .map(|(ip, key)| ip ^ key),
        );
        stun.send_to(&response, peer).await.unwrap();

        let (endpoint, _) = creation.await.unwrap().unwrap();
        assert!(
            endpoint
                .local_blob
                .candidates
                .iter()
                .any(|candidate| candidate.contains("2001:db8::124"))
        );
        endpoint.close().await;
    }

    #[tokio::test]
    async fn send_frame_enforces_size_and_close_never_deadlocks_on_full_queues() {
        let (viewer, mut vh) = Endpoint::new(Role::Controlling, EndpointConfig::default())
            .await
            .expect("viewer");
        let (device, mut dh) = Endpoint::new(Role::Answering, EndpointConfig::default())
            .await
            .expect("device");

        viewer.apply_remote(device.local_blob.clone()).await.unwrap();
        device.apply_remote(viewer.local_blob.clone()).await.unwrap();
        await_open(&mut vh, "viewer").await;
        await_open(&mut dh, "device").await;

        // Public entry point rejects empty and >MAX_FRAME immediately.
        assert!(viewer.send_frame(Vec::new()).await.is_err());
        assert!(viewer
            .send_frame(vec![0u8; frag::MAX_FRAME + 1])
            .await
            .is_err());

        // Close must complete immediately even without draining peer events.
        tokio::time::timeout(Duration::from_secs(2), viewer.close())
            .await
            .expect("viewer close must never deadlock");
        tokio::time::timeout(Duration::from_secs(2), device.close())
            .await
            .expect("device close must never deadlock");
    }
}
