use super::*;

/// Incoming viewer stream accepted by `omtc`'s `DerpListener`.
pub struct IncomingDerpStream {
    pub peer_key: [u8; 32],
    pub stream_id: u32,
    pub server_url: String,
    pub path: DerpTunnelPath,
    pub path_rx: tokio::sync::watch::Receiver<DerpTunnelPath>,
    pub stream: DuplexStream,
    /// Triggered by `omtc` ONLY AFTER visitor authentication (`authorized_keys`)
    /// succeeds, so candidate gathering and P2P sockets are never opened for
    /// unauthenticated peers. `None` when P2P is disabled or peer is relay-only.
    pub p2p_auth_ready: Option<oneshot::Sender<()>>,
    /// Held for the viewer's lifetime so the listener enforces viewer admission
    /// BEFORE sending `OPEN_ACK`.
    pub _permit: tokio::sync::OwnedSemaphorePermit,
}

/// Device-side (`omtc`) listener maintaining persistent Tailscale DERP /
/// IP-DERP connection(s) with automatic reconnect and dispatching incoming
/// viewer streams as `DuplexStream`s (direct P2P when hole-punching succeeds,
/// or DERP relay fallback).
pub fn spawn_derp_listeners(
    servers: Vec<DerpServerSpec>,
    keypair: DerpKeypair,
    cancel: tokio_util::sync::CancellationToken,
) -> mpsc::Receiver<IncomingDerpStream> {
    spawn_derp_listeners_with_options(
        servers,
        keypair,
        cancel,
        16,
        None,
        DerpTunnelOptions::default(),
    )
}

/// Like [`spawn_derp_listeners`], additionally enforcing a shared `max_viewers`
/// admission semaphore before sending `OPEN_ACK` and firing `first_ready` as
/// soon as at least one DERP server completes its handshake.
pub fn spawn_derp_listeners_with_ready(
    servers: Vec<DerpServerSpec>,
    keypair: DerpKeypair,
    cancel: tokio_util::sync::CancellationToken,
    max_viewers: usize,
    first_ready: Option<oneshot::Sender<()>>,
) -> mpsc::Receiver<IncomingDerpStream> {
    spawn_derp_listeners_with_options(
        servers,
        keypair,
        cancel,
        max_viewers,
        first_ready,
        DerpTunnelOptions::default(),
    )
}

/// Like [`spawn_derp_listeners_with_ready`] with explicit P2P / STUN options.
pub fn spawn_derp_listeners_with_options(
    servers: Vec<DerpServerSpec>,
    keypair: DerpKeypair,
    cancel: tokio_util::sync::CancellationToken,
    max_viewers: usize,
    first_ready: Option<oneshot::Sender<()>>,
    options: DerpTunnelOptions,
) -> mpsc::Receiver<IncomingDerpStream> {
    let (tx, rx) = mpsc::channel::<IncomingDerpStream>(max_viewers.max(1));
    let permits = Arc::new(tokio::sync::Semaphore::new(max_viewers.max(1)));
    let ready_slot = Arc::new(std::sync::Mutex::new(first_ready));
    let has_txt = servers.iter().any(DerpServerSpec::is_txt_discovery);
    tokio::spawn(async move {
        let mut active = HashMap::<Url, DerpListener>::new();
        let mut backoff = Duration::from_secs(1);
        loop {
            refresh_derp_listeners(&mut active, &servers, &cancel, |spec, preferred| {
                spawn_single_derp_listener(
                    spec,
                    keypair.clone(),
                    preferred,
                    options.clone(),
                    tx.clone(),
                    permits.clone(),
                    ready_slot.clone(),
                    cancel.child_token(),
                )
            }).await;
            if !has_txt || cancel.is_cancelled() {
                return;
            }
            let wait = if active.is_empty() {
                let wait = backoff;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                wait
            } else {
                backoff = Duration::from_secs(1);
                TXT_DISCOVERY_CACHE_TTL
            };
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
    rx
}

pub(super) struct DerpListener {
    stun_port: Option<u16>,
    cancel: tokio_util::sync::CancellationToken,
    pub(super) task: tokio::task::JoinHandle<()>,
}

impl DerpListener {
    pub(super) async fn stop(self) {
        self.cancel.cancel();
        if let Err(err) = self.task.await {
            tracing::warn!(%err, "DERP listener task failed");
        }
    }
}

pub(super) async fn refresh_derp_listeners(
    active: &mut HashMap<Url, DerpListener>,
    servers: &[DerpServerSpec],
    cancel: &tokio_util::sync::CancellationToken,
    start: impl Fn(DerpServerSpec, bool) -> DerpListener,
) {
    let mut next = HashMap::new();
    let candidates = derp_candidates(servers).take_until(cancel.cancelled());
    tokio::pin!(candidates);
    while let Some(candidate) = candidates.next().await {
        let (url, spec) = match candidate {
            Ok(candidate) => candidate,
            Err(err) => {
                tracing::warn!(%err, "DERP discovery failed");
                continue;
            }
        };
        if let Some(listener) = active.remove(&url) {
            // The STUN port is the only per-node setting supplied by TXT.
            if listener.stun_port == spec.stun_port {
                next.insert(url, listener);
                continue;
            }
            listener.stop().await;
        }
        next.insert(url, start(spec, next.is_empty()));
    }
    // Discovery already bounds stale answers. Reap withdrawn listeners before
    // another refresh can add the same URL and node key again.
    for (_, listener) in active.drain() {
        listener.stop().await;
    }
    *active = next;
}

/// A session that stayed connected this long was healthy, so its loss starts a
/// new incident instead of continuing the outage that grew the backoff.
const DERP_BACKOFF_RESET_AFTER: Duration = Duration::from_secs(30);
const DERP_BACKOFF_MIN: Duration = Duration::from_secs(1);
const DERP_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Backoff to wait before the next dial. `session_uptime` is `None` when the
/// attempt never connected. Short-lived sessions keep the grown value so a
/// server that accepts and then drops is not redialled every second.
pub(super) fn derp_retry_backoff(backoff: Duration, session_uptime: Option<Duration>) -> Duration {
    match session_uptime {
        Some(uptime) if uptime >= DERP_BACKOFF_RESET_AFTER => DERP_BACKOFF_MIN,
        _ => backoff,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_single_derp_listener(
    spec: DerpServerSpec,
    kp: DerpKeypair,
    preferred: bool,
    opts: DerpTunnelOptions,
    tx: mpsc::Sender<IncomingDerpStream>,
    permits: Arc<tokio::sync::Semaphore>,
    ready_slot: Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>,
    token: tokio_util::sync::CancellationToken,
) -> DerpListener {
    let cancel = token.clone();
    let stun_port = spec.stun_port;
    let task = tokio::spawn(async move {
        let mut backoff = DERP_BACKOFF_MIN;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            // Every disconnect of an established session is an `Err`, so the
            // session's own uptime decides whether the backoff starts over.
            let mut connected_at = None;
            let result = run_derp_listener_once(
                &spec,
                &kp,
                preferred,
                opts.clone(),
                &tx,
                &permits,
                &ready_slot,
                &cancel,
                &mut connected_at,
            )
            .await;
            backoff = derp_retry_backoff(backoff, connected_at.map(|at| at.elapsed()));
            match result {
                Ok(()) => {
                    backoff = DERP_BACKOFF_MIN;
                }
                Err(err) => {
                    tracing::warn!(
                        url = %spec.url,
                        error = %err,
                        retry_secs = backoff.as_secs(),
                        "DERP listener disconnected; will retry"
                    );
                }
            }
            let sleep_dur = omt_common::reconnect::jitter_backoff(backoff);
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(sleep_dur) => {}
            }
            backoff = (backoff * 2).min(DERP_BACKOFF_MAX);
        }
    });
    DerpListener { stun_port, cancel: token, task }
}

enum DerpInbound {
    Data(Vec<u8>),
    SwitchP2p,
}

struct ActiveDerpStream {
    tx: mpsc::Sender<DerpInbound>,
    sig_tx: Option<mpsc::Sender<Vec<u8>>>,
    expected_rx_seq: u32,
    p2p_nonce: Option<[u8; P2P_NONCE_LEN]>,
}

type StreamKey = ([u8; 32], u32);

#[allow(clippy::too_many_arguments)]
async fn negotiate_server_p2p_after_auth(
    spec: DerpServerSpec,
    peer_ip: Option<IpAddr>,
    stun_override: Option<SocketAddr>,
    keypair: DerpKeypair,
    peer_key: [u8; 32],
    stream_id: u32,
    session_nonce: [u8; P2P_NONCE_LEN],
    auth_ready_rx: oneshot::Receiver<()>,
    mut sig_rx: mpsc::Receiver<Vec<u8>>,
    tx_out: mpsc::Sender<DerpOutMsg>,
    p2p_sem: Arc<tokio::sync::Semaphore>,
    done_tx: oneshot::Sender<Option<(Endpoint, PathHandle, TransportKind)>>,
    cancel: tokio_util::sync::CancellationToken,
) {
    // 1. Wait until omtc's visitor authentication (`authorized_keys`) succeeds.
    // Unauthenticated peers NEVER trigger STUN, socket allocation, or candidate disclosure!
    let authed = tokio::select! {
        _ = cancel.cancelled() => false,
        res = auth_ready_rx => res.is_ok(),
    };
    if !authed {
        let _ = done_tx.send(None);
        return;
    }

    // Bound concurrent P2P handshakes on omtc as defense-in-depth.
    let _p2p_permit = tokio::select! {
        _ = cancel.cancelled() => { let _ = done_tx.send(None); return; }
        res = p2p_sem.acquire_owned() => match res {
            Ok(p) => p,
            Err(_) => { let _ = done_tx.send(None); return; }
        }
    };

    // 2. Notify omtn that visitor auth succeeded and P2P negotiation may begin.
    let Ok(ready_sealed) = seal_p2p_signal(
        &keypair,
        &peer_key,
        stream_id,
        P2P_ROLE_ANSWERING,
        session_nonce,
        DerpP2pSignal::Ready,
    ) else {
        let _ = done_tx.send(None);
        return;
    };
    let ready_pkt = encode_send_packet(
        &peer_key,
        &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 0, &ready_sealed),
    );
    if tx_out.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, ready_pkt)).await.is_err() {
        let _ = done_tx.send(None);
        return;
    }

    // 3. Wait for a valid, schema-validated Offer BEFORE allocating P2P sockets.
    let offer_res = tokio::time::timeout(DERP_P2P_SIGNAL_TIMEOUT, async {
        loop {
            let raw = tokio::select! {
                _ = cancel.cancelled() => return Err("cancelled".to_string()),
                msg = sig_rx.recv() => match msg {
                    Some(raw) => raw,
                    None => return Err("DERP stream closed before P2P Offer".to_string()),
                }
            };
            match open_p2p_signal(
                &keypair,
                &peer_key,
                stream_id,
                P2P_ROLE_CONTROLLING,
                session_nonce,
                &raw,
            ) {
                Ok(DerpP2pSignal::Offer(offer)) => return Ok(offer),
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!(stream_id, %err, "ignoring invalid P2P Offer signal");
                }
            }
        }
    })
    .await;

    let offer = match offer_res {
        Ok(Ok(o)) => o,
        _ => {
            let _ = done_tx.send(None);
            return;
        }
    };

    // 4. Gather dual-stack IPv4+IPv6 STUN + local candidates and send Answer.
    let mut candidate = if offer.is_some() {
        let (stun_server, extra_stun_server) =
            resolve_effective_stun_servers(&spec, peer_ip, stun_override).await;
        EndpointGuard(
            tokio::time::timeout(
                DERP_P2P_GATHER_TIMEOUT,
                Endpoint::new(
                    Role::Answering,
                    EndpointConfig {
                        stun_server,
                        extra_stun_server,
                    },
                ),
            )
            .await
            .ok()
            .and_then(Result::ok),
        )
    } else {
        EndpointGuard(None)
    };

    let answer_blob = if let (Some((ep, _)), Some(offer_blob)) = (candidate.0.as_ref(), offer) {
        if ep.apply_remote(offer_blob).await.is_ok() {
            Some(ep.local_blob.clone())
        } else {
            None
        }
    } else {
        None
    };

    let Ok(answer_sealed) = seal_p2p_signal(
        &keypair,
        &peer_key,
        stream_id,
        P2P_ROLE_ANSWERING,
        session_nonce,
        DerpP2pSignal::Answer(answer_blob),
    ) else {
        let _ = done_tx.send(None);
        return;
    };
    let answer_pkt = encode_send_packet(
        &peer_key,
        &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 2, &answer_sealed),
    );
    if tx_out.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, answer_pkt)).await.is_err() {
        let _ = done_tx.send(None);
        return;
    }

    // 5. Wait for Select from omtn.
    let select_res = tokio::time::timeout(DERP_P2P_SIGNAL_TIMEOUT, async {
        loop {
            let raw = tokio::select! {
                _ = cancel.cancelled() => return Err("cancelled".to_string()),
                msg = sig_rx.recv() => match msg {
                    Some(raw) => raw,
                    None => return Err("DERP stream closed before P2P Select".to_string()),
                }
            };
            match open_p2p_signal(
                &keypair,
                &peer_key,
                stream_id,
                P2P_ROLE_CONTROLLING,
                session_nonce,
                &raw,
            ) {
                Ok(DerpP2pSignal::Select { direct }) => return Ok(direct),
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!(stream_id, %err, "ignoring invalid P2P Select signal");
                }
            }
        }
    })
    .await;

    let want_direct = matches!(select_res, Ok(Ok(true)));
    let mut chosen: Option<(Endpoint, PathHandle, TransportKind)> = None;
    if want_direct {
        if let Some((endpoint, mut path)) = candidate.0.take() {
            if wait_p2p_open(&mut path).await {
                if let Some(kind) = endpoint.active_transport() {
                    chosen = Some((endpoint, path, kind));
                } else {
                    endpoint.close().await;
                }
            } else {
                tracing::warn!(stream_id, "P2P path did not open on answering side; declining Select");
                endpoint.close().await;
            }
        }
    }
    drop(candidate);

    // 6. Two-phase SelectAck: confirm ONLY if our side is actually open on P2P!
    let ack_direct = chosen.is_some();
    if let Ok(ack_sealed) = seal_p2p_signal(
        &keypair,
        &peer_key,
        stream_id,
        P2P_ROLE_ANSWERING,
        session_nonce,
        DerpP2pSignal::SelectAck { direct: ack_direct },
    ) {
        let ack_pkt = encode_send_packet(
            &peer_key,
            &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 4, &ack_sealed),
        );
        if tx_out.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, ack_pkt)).await.is_err() {
            if let Some((ep, _, _)) = chosen {
                ep.close().await;
            }
            let _ = done_tx.send(None);
            return;
        }
    } else {
        if let Some((ep, _, _)) = chosen {
            ep.close().await;
        }
        let _ = done_tx.send(None);
        return;
    }

    let _ = done_tx.send(chosen);
}

#[allow(clippy::too_many_arguments)]
fn spawn_server_derp_stream(
    server_url: String,
    peer_key: [u8; 32],
    stream_id: u32,
    skey: StreamKey,
    mut in_rx: mpsc::Receiver<DerpInbound>,
    tx_out: mpsc::Sender<DerpOutMsg>,
    active: Arc<Mutex<HashMap<StreamKey, ActiveDerpStream>>>,
    mut p2p_done_rx: Option<oneshot::Receiver<Option<(Endpoint, PathHandle, TransportKind)>>>,
    path_tx: tokio::sync::watch::Sender<DerpTunnelPath>,
    pump_cancel: tokio_util::sync::CancellationToken,
) -> DuplexStream {
    let (app_end, pipe) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        let (mut pipe_read, mut pipe_write) = tokio::io::split(pipe);
        let out_stop = tokio_util::sync::CancellationToken::new();
        let in_stop = tokio_util::sync::CancellationToken::new();
        let p2p_declined = Arc::new(std::sync::atomic::AtomicBool::new(p2p_done_rx.is_none()));

        let out_tx = tx_out.clone();
        let out_stop_child = out_stop.clone();
        let out_cancel = pump_cancel.clone();
        let mut out_task = tokio::spawn(async move {
            let mut buf = vec![0u8; MAX_PACKET_PAYLOAD];
            let mut out_seq = 1u32;
            let mut healthy = true;
            loop {
                let n = tokio::select! {
                    biased;
                    _ = out_stop_child.cancelled() => break,
                    _ = out_cancel.cancelled() => { healthy = false; break; }
                    res = pipe_read.read(&mut buf) => match res {
                        Ok(0) | Err(_) => { healthy = false; break; }
                        Ok(n) => n,
                    }
                };
                let pkt = encode_send_packet(
                    &peer_key,
                    &encode_omtd_packet(OMTD_KIND_DATA, stream_id, out_seq, &buf[..n]),
                );
                out_seq = out_seq.wrapping_add(1);
                let sent = tokio::select! {
                    _ = out_stop_child.cancelled() => { break; }
                    _ = out_cancel.cancelled() => false,
                    res = out_tx.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, pkt)) => res.is_ok(),
                };
                if !sent {
                    healthy = false;
                    break;
                }
            }
            (pipe_read, out_seq, healthy)
        });

        let in_stop_child = in_stop.clone();
        let in_cancel = pump_cancel.clone();
        let in_declined = p2p_declined.clone();
        let mut in_task = tokio::spawn(async move {
            let stop_reason = loop {
                let inbound = tokio::select! {
                    _ = in_stop_child.cancelled() => break InboundStop::Closed,
                    _ = in_cancel.cancelled() => break InboundStop::Closed,
                    msg = in_rx.recv() => msg,
                };
                match inbound {
                    Some(DerpInbound::Data(chunk)) => {
                        let wrote = tokio::select! {
                            _ = in_stop_child.cancelled() => false,
                            _ = in_cancel.cancelled() => false,
                            r = pipe_write.write_all(&chunk) => r.is_ok(),
                        };
                        if !wrote {
                            break InboundStop::Closed;
                        }
                    }
                    Some(DerpInbound::SwitchP2p) => {
                        if in_declined.load(std::sync::atomic::Ordering::Acquire) {
                            tracing::warn!(stream_id, "omtc received late SWITCH_P2P after P2P declined; closing stream");
                            break InboundStop::Closed;
                        }
                        break InboundStop::PeerSwitched;
                    }
                    None => break InboundStop::Closed,
                }
            };
            (pipe_write, stop_reason)
        });

        let mut in_done: Option<(tokio::io::WriteHalf<DuplexStream>, InboundStop)> = None;
        let mut out_done: Option<(tokio::io::ReadHalf<DuplexStream>, u32, bool)> = None;
        let mut upgrade_target: Option<(Endpoint, PathHandle, TransportKind)> = None;

        loop {
            let p2p_ready_fut = async {
                match p2p_done_rx.as_mut() {
                    Some(rx) => rx.await.ok().flatten(),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                upgraded = p2p_ready_fut => {
                    p2p_done_rx = None;
                    if let Some(entry) = active.lock().await.get_mut(&skey) {
                        entry.sig_tx = None;
                    }
                    if let Some(target) = upgraded {
                        upgrade_target = Some(target);
                        break;
                    } else {
                        p2p_declined.store(true, std::sync::atomic::Ordering::Release);
                        if in_done.is_some() {
                            break;
                        }
                    }
                }
                res = &mut in_task, if in_done.is_none() => {
                    match res {
                        Ok((pw, InboundStop::PeerSwitched)) => {
                            in_done = Some((pw, InboundStop::PeerSwitched));
                            if p2p_declined.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                        }
                        Ok((pw, InboundStop::Closed)) => {
                            in_done = Some((pw, InboundStop::Closed));
                            break;
                        }
                        Err(_) => break,
                    }
                }
                res = &mut out_task, if out_done.is_none() => {
                    if let Ok(v) = res {
                        out_done = Some(v);
                    }
                    break;
                }
            }
        }

        // Phase 2: Lossless, flushed, timeout-bounded cutover to direct P2P.
        let out_abort = out_task.abort_handle();
        let in_abort = in_task.abort_handle();
        let mut out_task_opt = Some(out_task);
        let mut in_task_opt = Some(in_task);
        if let Some((endpoint, path, kind)) = upgrade_target {
            out_stop.cancel();
            let cutover_res = tokio::time::timeout(DERP_P2P_SWITCH_DRAIN_TIMEOUT, async {
                let (pipe_read, out_seq, out_healthy) = match out_done.take() {
                    Some(v) => v,
                    None => out_task_opt
                        .take()
                        .ok_or_else(|| "out_task already consumed".to_string())?
                        .await
                        .map_err(|_| "out_task panicked".to_string())?,
                };
                if !out_healthy {
                    return Err("outbound DERP failed before switch".to_string());
                }
                let switch_pkt = encode_send_packet(
                    &peer_key,
                    &encode_omtd_packet(OMTD_KIND_SWITCH_P2P, stream_id, out_seq, &[]),
                );
                let (flush_tx, flush_rx) = oneshot::channel();
                tx_out
                    .send(DerpOutMsg::FlushedFrame(FRAME_SEND_PACKET, switch_pkt, flush_tx))
                    .await
                    .map_err(|_| "DERP writer closed before SWITCH_P2P".to_string())?;

                let in_fut = async {
                    match in_done.take() {
                        Some(v) => Ok(v),
                        None => in_task_opt
                            .take()
                            .ok_or_else(|| "in_task already consumed".to_string())?
                            .await
                            .map_err(|_| "in_task panicked".to_string()),
                    }
                };
                let flush_fut = async {
                    flush_rx
                        .await
                        .map_err(|_| "DERP writer dropped before flush".to_string())?
                };
                let (in_res, flush_res) = tokio::join!(in_fut, flush_fut);
                flush_res?;
                let (pipe_write, stop_reason) = in_res?;
                if !matches!(stop_reason, InboundStop::PeerSwitched) {
                    return Err("peer closed before SWITCH_P2P".to_string());
                }
                Ok::<DuplexStream, String>(pipe_read.unsplit(pipe_write))
            })
            .await;

            // Free the DERP relay stream slot immediately.
            active.lock().await.remove(&skey);
            match cutover_res {
                Ok(Ok(reunited_pipe)) => {
                    let _ = path_tx.send(DerpTunnelPath::Direct(kind));
                    tracing::info!(
                        url = %server_url,
                        stream_id,
                        transport = kind.as_str(),
                        "omtc seamlessly cut over Tailscale stream to direct P2P"
                    );
                    bridge_p2p_direct(reunited_pipe, endpoint, path, stream_id, kind).await;
                    return;
                }
                Ok(Err(err)) => {
                    tracing::warn!(stream_id, %err, "omtc DERP->P2P cutover failed; notifying peer");
                    endpoint.close().await;
                }
                Err(_) => {
                    tracing::warn!(stream_id, "omtc DERP->P2P cutover drain timed out; notifying peer");
                    endpoint.close().await;
                }
            }
        }

        // Normal or failed close on DERP relay path: ALWAYS notify peer with CLOSE.
        out_stop.cancel();
        in_stop.cancel();
        active.lock().await.remove(&skey);
        let final_seq = match out_done {
            Some((_, seq, _)) => seq,
            None => match out_task_opt.take() {
                Some(t) => match tokio::time::timeout(Duration::from_millis(200), t).await {
                    Ok(Ok((_, seq, _))) => seq,
                    _ => 0,
                },
                None => 0,
            },
        };
        out_abort.abort();
        in_abort.abort();
        let close = encode_send_packet(
            &peer_key,
            &encode_omtd_packet(OMTD_KIND_CLOSE, stream_id, final_seq, &[]),
        );
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            tx_out.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, close)),
        )
        .await;
        if let Some((mut pw, _)) = in_done {
            let _ = pw.shutdown().await;
        } else if let Some(t) = in_task_opt.take() {
            if let Ok(Ok((mut pw, _))) = tokio::time::timeout(Duration::from_millis(200), t).await {
                let _ = pw.shutdown().await;
            }
        }
    });
    app_end
}

#[allow(clippy::too_many_arguments)]
async fn run_derp_listener_once(
    spec: &DerpServerSpec,
    keypair: &DerpKeypair,
    preferred: bool,
    options: DerpTunnelOptions,
    incoming_tx: &mpsc::Sender<IncomingDerpStream>,
    permits: &Arc<tokio::sync::Semaphore>,
    ready_slot: &Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>,
    cancel: &tokio_util::sync::CancellationToken,
    connected_at: &mut Option<tokio::time::Instant>,
) -> Result<(), String> {
    if let Some(ref notify) = options.reconnect_notify {
        notify.notify_one();
    }
    let matched_token = options.token_for(spec);
    let conn = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(()),
        conn = connect_derp_client(spec, keypair, preferred, matched_token) => conn?,
    };
    *connected_at = Some(tokio::time::Instant::now());
    let peer_ip = conn.peer_ip;
    if let Some(tx) = ready_slot.lock().unwrap().take() {
        let _ = tx.send(());
    }
    tracing::info!(
        url = %spec.url,
        ip_derp = spec.ip_derp,
        p2p_enabled = options.p2p_enabled,
        node_key = %keypair.node_key_string(),
        "omtc connected to Tailscale DERP server"
    );
    let (mut reader, writer) = tokio::io::split(conn.io);
    let conn_cancel = cancel.child_token();
    let (tx_out, writer_task) = spawn_derp_writer(writer, conn_cancel.clone(), 256);

    let active: Arc<Mutex<HashMap<StreamKey, ActiveDerpStream>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let p2p_sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_P2P_NEGOTIATIONS));
    const DERP_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

    let result = loop {
        let frame = tokio::select! {
            biased;
            _ = cancel.cancelled() => break Ok(()),
            _ = conn_cancel.cancelled() => break Err("DERP writer closed".into()),
            res = tokio::time::timeout(DERP_READ_IDLE_TIMEOUT, read_derp_frame(&mut reader)) => match res {
                Ok(Ok(f)) => f,
                Ok(Err(e)) => break Err(e),
                Err(_) => break Err("DERP connection idle read timeout".into()),
            }
        };
        let (ftype, payload) = frame;
        match ftype {
            FRAME_RECV_PACKET if payload.len() >= 32 + OMTD_HEADER_LEN => {
                let peer_key: [u8; 32] = payload[0..32].try_into().unwrap();
                let Some((kind, stream_id, seq, body)) = decode_omtd_packet(&payload[32..]) else {
                    continue;
                };
                let skey = (peer_key, stream_id);
                match kind {
                    OMTD_KIND_OPEN => {
                        let mut guard = active.lock().await;
                        if let Some(existing) = guard.get(&skey) {
                            let ack_body = existing
                                .p2p_nonce
                                .map(encode_open_ack_p2p_body)
                                .unwrap_or_default();
                            let ack = encode_send_packet(
                                &peer_key,
                                &encode_omtd_packet(OMTD_KIND_OPEN_ACK, stream_id, 0, &ack_body),
                            );
                            let _ = tx_out.try_send(DerpOutMsg::Frame(FRAME_SEND_PACKET, ack));
                            continue;
                        }
                        let permit = if guard.len() < 32 {
                            permits.clone().try_acquire_owned().ok()
                        } else {
                            None
                        };
                        let Some(permit) = permit else {
                            tracing::warn!("DERP listener viewer/stream cap reached; rejecting OPEN");
                            let close = encode_send_packet(
                                &peer_key,
                                &encode_omtd_packet(OMTD_KIND_CLOSE, stream_id, 0, &[]),
                            );
                            let _ = tx_out.try_send(DerpOutMsg::Frame(FRAME_SEND_PACKET, close));
                            continue;
                        };
                        let Ok(incoming_slot) = incoming_tx.try_reserve() else {
                            tracing::warn!("DERP listener incoming queue full; rejecting OPEN");
                            let close = encode_send_packet(
                                &peer_key,
                                &encode_omtd_packet(OMTD_KIND_CLOSE, stream_id, 0, &[]),
                            );
                            let _ = tx_out.try_send(DerpOutMsg::Frame(FRAME_SEND_PACKET, close));
                            continue;
                        };
                        let use_p2p = options.p2p_enabled && body == OMTD_OPEN_CAP_P2P;
                        let p2p_nonce = if use_p2p {
                            let mut n = [0u8; P2P_NONCE_LEN];
                            if getrandom::fill(&mut n).is_ok() {
                                Some(n)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let (in_tx, in_rx) = mpsc::channel::<DerpInbound>(64);
                        let initial_path = DerpTunnelPath::DerpRelay(spec.url.clone());
                        let (path_tx, path_rx) = tokio::sync::watch::channel(initial_path.clone());
                        let (sig_tx, p2p_done_rx, p2p_auth_ready) = if let Some(nonce) = p2p_nonce {
                            let (stx, srx) = mpsc::channel::<Vec<u8>>(16);
                            let (dtx, drx) =
                                oneshot::channel::<Option<(Endpoint, PathHandle, TransportKind)>>();
                            let (atx, arx) = oneshot::channel::<()>();
                            tokio::spawn(negotiate_server_p2p_after_auth(
                                spec.clone(),
                                peer_ip,
                                options.stun_override,
                                keypair.clone(),
                                peer_key,
                                stream_id,
                                nonce,
                                arx,
                                srx,
                                tx_out.clone(),
                                p2p_sem.clone(),
                                dtx,
                                cancel.clone(),
                            ));
                            (Some(stx), Some(drx), Some(atx))
                        } else {
                            (None, None, None)
                        };
                        guard.insert(
                            skey,
                            ActiveDerpStream {
                                tx: in_tx,
                                sig_tx,
                                expected_rx_seq: 1,
                                p2p_nonce,
                            },
                        );
                        drop(guard);

                        let app_end = spawn_server_derp_stream(
                            spec.url.clone(),
                            peer_key,
                            stream_id,
                            skey,
                            in_rx,
                            tx_out.clone(),
                            active.clone(),
                            p2p_done_rx,
                            path_tx,
                            cancel.clone(),
                        );
                        incoming_slot.send(IncomingDerpStream {
                            peer_key,
                            stream_id,
                            server_url: spec.url.clone(),
                            path: initial_path,
                            path_rx,
                            stream: app_end,
                            p2p_auth_ready,
                            _permit: permit,
                        });
                        let ack_body = p2p_nonce.map(encode_open_ack_p2p_body).unwrap_or_default();
                        let ack = encode_send_packet(
                            &peer_key,
                            &encode_omtd_packet(OMTD_KIND_OPEN_ACK, stream_id, 0, &ack_body),
                        );
                        let _ = tx_out.try_send(DerpOutMsg::Frame(FRAME_SEND_PACKET, ack));
                    }
                    OMTD_KIND_P2P_SIGNAL => {
                        if body.len() <= MAX_P2P_SIGNAL_LEN {
                            let guard = active.lock().await;
                            if let Some(sig_tx) = guard.get(&skey).and_then(|e| e.sig_tx.as_ref()) {
                                let _ = sig_tx.try_send(body.to_vec());
                            }
                        }
                    }
                    OMTD_KIND_DATA | OMTD_KIND_SWITCH_P2P => {
                        let item = if kind == OMTD_KIND_DATA {
                            DerpInbound::Data(body.to_vec())
                        } else {
                            DerpInbound::SwitchP2p
                        };
                        let mut guard = active.lock().await;
                        let drop_stream = if let Some(entry) = guard.get_mut(&skey) {
                            if seq != entry.expected_rx_seq {
                                tracing::warn!(
                                    stream_id,
                                    expected = entry.expected_rx_seq,
                                    got = seq,
                                    "DERP inbound packet loss/reorder; closing stream"
                                );
                                true
                            } else {
                                entry.expected_rx_seq = entry.expected_rx_seq.wrapping_add(1);
                                match entry.tx.try_send(item) {
                                    Ok(()) => false,
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        tracing::warn!(
                                            stream_id,
                                            "slow DERP stream exceeded queue budget; closing stream to prevent HoL blocking"
                                        );
                                        true
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => true,
                                }
                            }
                        } else {
                            false
                        };
                        if drop_stream {
                            guard.remove(&skey);
                            let close = encode_send_packet(
                                &peer_key,
                                &encode_omtd_packet(OMTD_KIND_CLOSE, stream_id, 0, &[]),
                            );
                            let _ = tx_out.try_send(DerpOutMsg::Frame(FRAME_SEND_PACKET, close));
                        }
                    }
                    OMTD_KIND_CLOSE => {
                        active.lock().await.remove(&skey);
                    }
                    _ => {}
                }
            }
            FRAME_PEER_GONE if payload.len() >= 32 => {
                let peer_key: [u8; 32] = payload[0..32].try_into().unwrap();
                active.lock().await.retain(|(pk, _), _| *pk != peer_key);
            }
            FRAME_PING => {
                let _ = tx_out.try_send(DerpOutMsg::Frame(FRAME_PONG, payload));
            }
            FRAME_KEEP_ALIVE | FRAME_HEALTH | FRAME_PONG => {}
            FRAME_RESTARTING => break Err("DERP server restarting".into()),
            _ => {}
        }
    };

    conn_cancel.cancel();
    writer_task.abort();
    let _ = writer_task.await;
    active.lock().await.clear();
    result
}
