use super::*;

/// Client-side (`omtn`) connect to a remote `omtc` node over Tailscale DERP /
/// IP-DERP, automatically attempting STUN + Direct-TCP / WebRTC UDP P2P upgrade
/// over encrypted DERP signaling with zero-reconnect fallback to DERP relay.
pub async fn connect_derp_tunnel(endpoint: &TailscaleEndpoint) -> Result<DerpTunnel, String> {
    connect_derp_tunnel_with_options(endpoint, DerpTunnelOptions::default()).await
}

/// Like [`connect_derp_tunnel`] with explicit P2P / STUN options.
pub async fn connect_derp_tunnel_with_options(
    endpoint: &TailscaleEndpoint,
    options: DerpTunnelOptions,
) -> Result<DerpTunnel, String> {
    connect_derp_tunnel_with_setup(endpoint, options, |_, _| std::future::ready(()))
        .await
        .map(|(tunnel, ())| tunnel)
}

/// Run registration only for candidates we actually dial. The winning
/// registration is returned to its owner for renewal.
pub async fn connect_derp_tunnel_with_setup<T, F: Future<Output = T>>(
    endpoint: &TailscaleEndpoint,
    options: DerpTunnelOptions,
    setup: impl Fn(&DerpServerSpec, [u8; 32]) -> F,
) -> Result<(DerpTunnel, T), String> {
    endpoint.validate()?;
    let target_key = endpoint.node_key_bytes()?;
    let dial = |server: DerpServerSpec| {
        let setup = &setup;
        let options = options.clone();
        async move {
            let keypair = options.client_keypair.clone().unwrap_or_else(DerpKeypair::generate);
            let setup = setup(&server, *keypair.public_bytes());
            let (transport, registration) = prepare_derp_transport(&server, setup).await?;
            let tunnel =
                connect_derp_tunnel_single(&server, target_key, options, keypair, transport).await?;
            Ok((tunnel, registration))
        }
    };
    let servers = &endpoint.derp_servers;
    let connected = if servers.iter().any(DerpServerSpec::is_txt_discovery) {
        first_discovered_connection(servers, dial).await
    } else {
        let attempts = derp_candidates(servers).map(|candidate| {
            let dial = &dial;
            async move { dial(candidate?.1).await }
        });
        first_connected(attempts, "no DERP servers configured".into()).await
    };
    connected.map_err(|err| format!("Tailscale DERP connection failed: {err}"))
}

async fn first_discovered_connection<T, F: Future<Output = Result<T, String>>>(
    servers: &[DerpServerSpec],
    dial: impl Fn(DerpServerSpec) -> F,
) -> Result<T, String> {
    let mut ready = BTreeMap::new();
    let mut resolving = BTreeSet::new();
    let mut lookups = Vec::new();
    for (index, (spec, domain)) in derp_sources(servers).enumerate() {
        if let Some(name) = domain {
            resolving.insert(index);
            lookups.push(async move { (index, discover_derp_domain(name).await) });
        } else {
            ready.insert((index, 0), spec.clone());
        }
    }
    let mut lookups = Some(stream::iter(lookups).buffer_unordered(DERP_TXT_CONCURRENCY));
    let mut candidates = DerpCandidateSet::new(servers, true);
    let mut pending = FuturesUnordered::new();
    let mut error = "no DERP servers configured".into();
    let mut next_at = tokio::time::Instant::now();
    let mut prefer_earlier_until = next_at + DERP_DIAL_STAGGER;
    loop {
        // One grace period for discovery, shared by all lower-priority relays.
        // Pick from current results at launch time, including during staggering.
        let earlier_pending = resolving.first().zip(ready.first_key_value())
            .is_some_and(|(&earlier, (&(index, _), _))| earlier < index);
        let dial_at = if earlier_pending {
            next_at.max(prefer_earlier_until)
        } else {
            next_at
        };
        let dial_first = !ready.is_empty() && !earlier_pending && dial_at <= tokio::time::Instant::now();
        tokio::select! {
            biased;
            Some(result) = pending.next(), if !pending.is_empty() => match result {
                Ok(connection) => return Ok(connection),
                Err(reason) => {
                    error = reason;
                    next_at = tokio::time::Instant::now();
                    prefer_earlier_until = next_at;
                }
            },
            Some((index, result)) = async { lookups.as_mut()?.next().await }, if !dial_first => {
                resolving.remove(&index);
                match result {
                    Ok(entries) => {
                        ready.extend(entries.into_iter().enumerate().map(|(order, spec)| ((index, order), spec)));
                    }
                    Err(reason) => error = reason,
                }
            },
            _ = async {
                if dial_at > tokio::time::Instant::now() {
                    tokio::time::sleep_until(dial_at).await;
                }
            }, if !ready.is_empty() => {
                let (_, spec) = ready.pop_first().unwrap();
                match candidates.include(spec) {
                    Ok(Some((_, spec))) => {
                        pending.push(dial(spec));
                        next_at = tokio::time::Instant::now() + DERP_DIAL_STAGGER;
                        if candidates.full() {
                            ready.clear();
                            resolving.clear();
                            lookups = None;
                        }
                    }
                    Ok(None) => {}
                    Err(reason) => error = reason,
                }
            }
            else => return Err(error),
        }
    }
}

async fn connect_derp_tunnel_single(
    server: &DerpServerSpec,
    target_key: [u8; 32],
    options: DerpTunnelOptions,
    keypair: DerpKeypair,
    transport: DerpTransport,
) -> Result<DerpTunnel, String> {
    let conn = upgrade_derp_transport(transport, &keypair, true, options.token_for(server)).await?;
    let peer_ip = conn.peer_ip;

    let mut sid_bytes = [0u8; 4];
    getrandom::fill(&mut sid_bytes).map_err(|e| format!("RNG error: {e}"))?;
    let stream_id = u32::from_be_bytes(sid_bytes).max(1);

    let (mut reader, mut writer) = tokio::io::split(conn.io);
    let conn_stop = tokio_util::sync::CancellationToken::new();

    // Single cancel-safe reader task for the ENTIRE lifetime of this DERP TCP
    // connection. Guarded by RAII `HandshakeGuard` so if this future is dropped
    // during multi-DERP or Happy Eyeballs racing, the reader and socket are freed immediately.
    let (rx_frames_tx, mut rx_frames) = mpsc::channel::<Result<(u8, Vec<u8>), String>>(128);
    let reader_stop = conn_stop.clone();
    let reader_task = tokio::spawn(async move {
        loop {
            let res = tokio::select! {
                _ = reader_stop.cancelled() => break,
                r = read_derp_frame(&mut reader) => r,
            };
            let is_err = res.is_err();
            if rx_frames_tx.send(res).await.is_err() || is_err {
                break;
            }
        }
    });
    let handshake_guard = HandshakeGuard::new(conn_stop.clone(), reader_task);

    let open_cap = if options.p2p_enabled {
        OMTD_OPEN_CAP_P2P
    } else {
        &[]
    };
    let open_pkt = encode_send_packet(
        &target_key,
        &encode_omtd_packet(OMTD_KIND_OPEN, stream_id, 0, open_cap),
    );
    write_derp_frame(&mut writer, FRAME_SEND_PACKET, &open_pkt).await?;

    let deadline = tokio::time::Instant::now() + DERP_OPEN_TIMEOUT;
    let mut retry = tokio::time::interval(Duration::from_millis(500));
    retry.tick().await;
    let p2p_nonce: Option<[u8; P2P_NONCE_LEN]> = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for device over DERP (device may be offline)".into());
        }
        tokio::select! {
            _ = tokio::time::sleep(remaining) => {
                return Err("timed out waiting for device over DERP (device may be offline)".into());
            }
            _ = retry.tick() => {
                write_derp_frame(&mut writer, FRAME_SEND_PACKET, &open_pkt).await?;
            }
            msg = rx_frames.recv() => {
                let (ftype, payload) = match msg {
                    Some(Ok(frame)) => frame,
                    Some(Err(_)) | None => {
                        return Err("DERP connection closed before stream opened".into());
                    }
                };
                match ftype {
                    FRAME_RECV_PACKET if payload.len() >= 32 + OMTD_HEADER_LEN => {
                        if payload[0..32] == target_key {
                            if let Some((kind, sid, _seq, body)) = decode_omtd_packet(&payload[32..]) {
                                if sid == stream_id {
                                    match kind {
                                        OMTD_KIND_OPEN_ACK => {
                                            break if options.p2p_enabled {
                                                parse_open_ack_p2p_nonce(body)
                                            } else {
                                                None
                                            };
                                        }
                                        OMTD_KIND_CLOSE => {
                                            return Err("remote device rejected or closed DERP stream".into());
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    FRAME_PEER_GONE if payload.len() >= 32 && payload[0..32] == target_key => {
                        return Err("target device is offline on this DERP server".into());
                    }
                    FRAME_PING => {
                        let _ = write_derp_frame(&mut writer, FRAME_PONG, &payload).await;
                    }
                    FRAME_RESTARTING => {
                        return Err("DERP server restarting".into());
                    }
                    _ => {}
                }
            }
        }
    };

    let (conn_stop, reader_task) = handshake_guard.disarm();
    let (tx_out, writer_task) = spawn_derp_writer(writer, conn_stop.clone(), 128);
    let (client_end, pipe) = tokio::io::duplex(256 * 1024);
    let initial_path = DerpTunnelPath::DerpRelay(server.url.clone());
    let (path_tx, path_rx) = tokio::sync::watch::channel(initial_path.clone());

    let (sig_tx, p2p_done_rx) = if let Some(session_nonce) = p2p_nonce {
        let (stx, srx) = mpsc::channel::<Vec<u8>>(16);
        let (dtx, drx) = oneshot::channel::<Option<(Endpoint, PathHandle, TransportKind)>>();
        tokio::spawn(negotiate_client_p2p_after_ready(
            server.clone(),
            peer_ip,
            options.stun_override,
            keypair,
            target_key,
            stream_id,
            session_nonce,
            srx,
            tx_out.clone(),
            dtx,
            conn_stop.clone(),
        ));
        (Some(stx), Some(drx))
    } else {
        (None, None)
    };

    tokio::spawn(drive_client_derp_tunnel(
        server.url.clone(),
        target_key,
        stream_id,
        pipe,
        rx_frames,
        tx_out,
        sig_tx,
        p2p_done_rx,
        path_tx,
        conn_stop,
        reader_task,
        writer_task,
    ));

    Ok(DerpTunnel {
        stream: client_end,
        path: initial_path,
        path_rx,
    })
}

#[allow(clippy::too_many_arguments)]
async fn negotiate_client_p2p_after_ready(
    server: DerpServerSpec,
    peer_ip: Option<IpAddr>,
    stun_override: Option<SocketAddr>,
    keypair: DerpKeypair,
    target_key: [u8; 32],
    stream_id: u32,
    session_nonce: [u8; P2P_NONCE_LEN],
    mut sig_rx: mpsc::Receiver<Vec<u8>>,
    tx_out: mpsc::Sender<DerpOutMsg>,
    done_tx: oneshot::Sender<Option<(Endpoint, PathHandle, TransportKind)>>,
    cancel: tokio_util::sync::CancellationToken,
) {
    // 1. Wait until omtc authorizes the visitor and sends Ready (bounded only by
    // tunnel lifetime so TOFU confirmation never expires this wait).
    loop {
        let raw = tokio::select! {
            _ = cancel.cancelled() => { let _ = done_tx.send(None); return; }
            msg = sig_rx.recv() => match msg {
                Some(raw) => raw,
                None => { let _ = done_tx.send(None); return; }
            }
        };
        match open_p2p_signal(
            &keypair,
            &target_key,
            stream_id,
            P2P_ROLE_ANSWERING,
            session_nonce,
            &raw,
        ) {
            Ok(DerpP2pSignal::Ready) => break,
            Ok(_) => continue,
            Err(err) => {
                tracing::warn!(stream_id, %err, "ignoring invalid DERP P2P signal before Ready");
            }
        }
    }

    // 2. Gather dual-stack IPv4+IPv6 STUN + host candidates and send Offer.
    let (stun_server, extra_stun_server) =
        resolve_effective_stun_servers(&server, peer_ip, stun_override).await;
    let mut candidate = EndpointGuard(
        tokio::time::timeout(
            DERP_P2P_GATHER_TIMEOUT,
            Endpoint::new(
                Role::Controlling,
                EndpointConfig {
                    stun_server,
                    extra_stun_server,
                },
            ),
        )
        .await
        .ok()
        .and_then(Result::ok),
    );
    let offer_blob = candidate.0.as_ref().map(|(ep, _)| ep.local_blob.clone());
    let Ok(offer_sealed) = seal_p2p_signal(
        &keypair,
        &target_key,
        stream_id,
        P2P_ROLE_CONTROLLING,
        session_nonce,
        DerpP2pSignal::Offer(offer_blob),
    ) else {
        let _ = done_tx.send(None);
        return;
    };
    let offer_pkt = encode_send_packet(
        &target_key,
        &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 1, &offer_sealed),
    );
    if tx_out.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, offer_pkt)).await.is_err() {
        let _ = done_tx.send(None);
        return;
    }

    // 3. Wait for encrypted, validated Answer from omtc.
    let answer_blob = tokio::time::timeout(DERP_P2P_SIGNAL_TIMEOUT, async {
        loop {
            let raw = tokio::select! {
                _ = cancel.cancelled() => return None,
                msg = sig_rx.recv() => msg?,
            };
            match open_p2p_signal(
                &keypair,
                &target_key,
                stream_id,
                P2P_ROLE_ANSWERING,
                session_nonce,
                &raw,
            ) {
                Ok(DerpP2pSignal::Answer(ans)) => return ans,
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!(stream_id, %err, "ignoring invalid DERP P2P Answer");
                }
            }
        }
    })
    .await
    .ok()
    .flatten();

    // 4. Attempt Direct-TCP + WebRTC UDP punch.
    let p2p_open = if let (Some((ep, path)), Some(ans)) = (candidate.0.as_mut(), answer_blob) {
        ep.apply_remote(ans).await.is_ok() && wait_p2p_open(path).await
    } else {
        false
    };

    // 5. Two-phase commit: send Select and wait for omtc's SelectAck BEFORE
    // committing or dropping the DERP relay.
    let Ok(select_sealed) = seal_p2p_signal(
        &keypair,
        &target_key,
        stream_id,
        P2P_ROLE_CONTROLLING,
        session_nonce,
        DerpP2pSignal::Select { direct: p2p_open },
    ) else {
        let _ = done_tx.send(None);
        return;
    };
    let select_pkt = encode_send_packet(
        &target_key,
        &encode_omtd_packet(OMTD_KIND_P2P_SIGNAL, stream_id, 3, &select_sealed),
    );
    if tx_out.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, select_pkt)).await.is_err() {
        let _ = done_tx.send(None);
        return;
    }

    let peer_accepted = tokio::time::timeout(DERP_P2P_SELECT_ACK_TIMEOUT, async {
        loop {
            let raw = tokio::select! {
                _ = cancel.cancelled() => return None,
                msg = sig_rx.recv() => msg?,
            };
            match open_p2p_signal(
                &keypair,
                &target_key,
                stream_id,
                P2P_ROLE_ANSWERING,
                session_nonce,
                &raw,
            ) {
                Ok(DerpP2pSignal::SelectAck { direct }) => return Some(direct),
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!(stream_id, %err, "ignoring invalid DERP P2P SelectAck");
                }
            }
        }
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false);

    if p2p_open && peer_accepted {
        if let Some((endpoint, path)) = candidate.0.take() {
            if let Some(kind) = endpoint.active_transport() {
                let _ = done_tx.send(Some((endpoint, path, kind)));
                return;
            }
            endpoint.close().await;
        }
    }
    drop(candidate);
    tracing::info!(
        url = %server.url,
        stream_id,
        p2p_open,
        peer_accepted,
        "Tailscale DERP P2P upgrade declined or did not open; staying on DERP relay"
    );
    let _ = done_tx.send(None);
}

#[allow(clippy::too_many_arguments)]
async fn drive_client_derp_tunnel(
    server_url: String,
    target_key: [u8; 32],
    stream_id: u32,
    pipe: DuplexStream,
    mut rx_frames: mpsc::Receiver<Result<(u8, Vec<u8>), String>>,
    tx_out: mpsc::Sender<DerpOutMsg>,
    sig_tx: Option<mpsc::Sender<Vec<u8>>>,
    mut p2p_done_rx: Option<oneshot::Receiver<Option<(Endpoint, PathHandle, TransportKind)>>>,
    path_tx: tokio::sync::watch::Sender<DerpTunnelPath>,
    conn_stop: tokio_util::sync::CancellationToken,
    reader_task: tokio::task::JoinHandle<()>,
    writer_task: tokio::task::JoinHandle<()>,
) {
    let (mut pipe_read, mut pipe_write) = tokio::io::split(pipe);
    let out_stop = tokio_util::sync::CancellationToken::new();
    let in_stop = tokio_util::sync::CancellationToken::new();
    let p2p_declined = Arc::new(std::sync::atomic::AtomicBool::new(p2p_done_rx.is_none()));

    // Independent outbound task: reads `pipe_read` -> DERP DATA until `out_stop` or EOF.
    let out_tx = tx_out.clone();
    let out_stop_child = out_stop.clone();
    let out_conn_stop = conn_stop.clone();
    let mut out_task = tokio::spawn(async move {
        let mut buf = vec![0u8; MAX_PACKET_PAYLOAD];
        let mut out_seq = 1u32;
        let mut healthy = true;
        loop {
            let n = tokio::select! {
                biased;
                _ = out_stop_child.cancelled() => break,
                _ = out_conn_stop.cancelled() => { healthy = false; break; }
                res = pipe_read.read(&mut buf) => match res {
                    Ok(0) | Err(_) => { healthy = false; break; }
                    Ok(n) => n,
                }
            };
            let pkt = encode_send_packet(
                &target_key,
                &encode_omtd_packet(OMTD_KIND_DATA, stream_id, out_seq, &buf[..n]),
            );
            out_seq = out_seq.wrapping_add(1);
            let sent = tokio::select! {
                _ = out_stop_child.cancelled() => { break; }
                _ = out_conn_stop.cancelled() => false,
                res = out_tx.send(DerpOutMsg::Frame(FRAME_SEND_PACKET, pkt)) => res.is_ok(),
            };
            if !sent {
                healthy = false;
                break;
            }
        }
        (pipe_read, out_seq, healthy)
    });

    // Independent inbound task: reads DERP frames -> writes `pipe_write`, never blocked by outbound.
    let in_tx = tx_out.clone();
    let in_stop_child = in_stop.clone();
    let in_conn_stop = conn_stop.clone();
    let in_declined = p2p_declined.clone();
    let mut in_task = tokio::spawn(async move {
        let mut expected_rx_seq = 1u32;
        let mut sig_tx = sig_tx;
        let stop_reason = loop {
            let frame_msg = tokio::select! {
                _ = in_stop_child.cancelled() => break InboundStop::Closed,
                _ = in_conn_stop.cancelled() => break InboundStop::Closed,
                msg = rx_frames.recv() => msg,
            };
            let Some(Ok((ftype, payload))) = frame_msg else {
                break InboundStop::Closed;
            };
            match ftype {
                FRAME_RECV_PACKET if payload.len() >= 32 + OMTD_HEADER_LEN => {
                    if payload[0..32] != target_key {
                        continue;
                    }
                    let Some((kind, sid, seq, body)) = decode_omtd_packet(&payload[32..]) else {
                        continue;
                    };
                    if sid != stream_id {
                        continue;
                    }
                    match kind {
                        OMTD_KIND_DATA => {
                            if seq != expected_rx_seq {
                                tracing::warn!(
                                    stream_id,
                                    expected = expected_rx_seq,
                                    got = seq,
                                    "DERP packet loss/reorder detected; closing stream"
                                );
                                break InboundStop::Closed;
                            }
                            expected_rx_seq = expected_rx_seq.wrapping_add(1);
                            let wrote = tokio::select! {
                                _ = in_stop_child.cancelled() => false,
                                _ = in_conn_stop.cancelled() => false,
                                r = pipe_write.write_all(body) => r.is_ok(),
                            };
                            if !wrote {
                                break InboundStop::Closed;
                            }
                        }
                        OMTD_KIND_SWITCH_P2P => {
                            if seq != expected_rx_seq {
                                tracing::warn!(stream_id, "out-of-order SWITCH_P2P; closing stream");
                                break InboundStop::Closed;
                            }
                            if in_declined.load(std::sync::atomic::Ordering::Acquire) {
                                tracing::warn!(stream_id, "late SWITCH_P2P after P2P declined; closing stream");
                                break InboundStop::Closed;
                            }
                            break InboundStop::PeerSwitched;
                        }
                        OMTD_KIND_P2P_SIGNAL => {
                            if !in_declined.load(std::sync::atomic::Ordering::Acquire)
                                && body.len() <= MAX_P2P_SIGNAL_LEN
                            {
                                if let Some(stx) = sig_tx.as_ref() {
                                    let _ = stx.try_send(body.to_vec());
                                }
                            } else if in_declined.load(std::sync::atomic::Ordering::Acquire) {
                                sig_tx = None;
                            }
                        }
                        OMTD_KIND_CLOSE => break InboundStop::Closed,
                        _ => {}
                    }
                }
                FRAME_PEER_GONE if payload.len() >= 32 && payload[0..32] == target_key => {
                    break InboundStop::Closed;
                }
                FRAME_PING => {
                    let _ = in_tx.try_send(DerpOutMsg::Frame(FRAME_PONG, payload));
                }
                FRAME_KEEP_ALIVE | FRAME_HEALTH | FRAME_PONG => {}
                FRAME_RESTARTING => break InboundStop::Closed,
                _ => {}
            }
        };
        (pipe_write, stop_reason)
    });

    // Coordinate Phase 1: wait for P2P cutover trigger OR either direction exiting.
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
            // Send SWITCH_P2P and require explicit writer flush confirmation so
            // all preceding DATA + SWITCH_P2P are physically flushed before closing DERP.
            let switch_pkt = encode_send_packet(
                &target_key,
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

        match cutover_res {
            Ok(Ok(reunited_pipe)) => {
                conn_stop.cancel();
                reader_task.abort();
                writer_task.abort();
                let _ = path_tx.send(DerpTunnelPath::Direct(kind));
                tracing::info!(
                    url = %server_url,
                    stream_id,
                    transport = kind.as_str(),
                    "Tailscale DERP seamlessly cut over to direct P2P; DERP socket closed"
                );
                bridge_p2p_direct(reunited_pipe, endpoint, path).await;
                return;
            }
            Ok(Err(err)) => {
                tracing::warn!(stream_id, %err, "DERP->P2P cutover failed; closing stream");
                endpoint.close().await;
            }
            Err(_) => {
                tracing::warn!(stream_id, "DERP->P2P cutover drain timed out; closing stream");
                endpoint.close().await;
            }
        }
    }

    // Normal or failed close on DERP relay path: always notify peer with CLOSE.
    out_stop.cancel();
    in_stop.cancel();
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
    let close_pkt = encode_send_packet(
        &target_key,
        &encode_omtd_packet(OMTD_KIND_CLOSE, stream_id, final_seq, &[]),
    );
    let (flush_tx, flush_rx) = oneshot::channel();
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let _ = tx_out
            .send(DerpOutMsg::FlushedFrame(FRAME_SEND_PACKET, close_pkt, flush_tx))
            .await;
        let _ = flush_rx.await;
    })
    .await;
    conn_stop.cancel();
    reader_task.abort();
    writer_task.abort();
    if let Some((mut pw, _)) = in_done {
        let _ = pw.shutdown().await;
    } else if let Some(t) = in_task_opt.take() {
        if let Ok(Ok((mut pw, _))) = tokio::time::timeout(Duration::from_millis(200), t).await {
            let _ = pw.shutdown().await;
        }
    }
}
