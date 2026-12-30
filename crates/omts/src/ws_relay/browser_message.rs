//! Browser-to-server frame dispatch: forwarding to the routed omtc (with the
//! offline gate), files-CWD sync, and typed offline replies for chunked file
//! transfers.

use super::*;

/// For chunked file-transfer ops sent by the browser to an offline device,
/// synthesize a properly-typed *_resp TerminalMessage frame so the browser's
/// per-transfer-id callback fires immediately instead of waiting for the
/// 30s chunk watchdog.
///
/// Returns `None` for non-chunked types or types that don't need a typed
/// reply (e.g. `TYPE_FILE_TRANSFER_CANCEL` — the browser already gave up).
/// The envelope shape mirrors the omtc reply path (see
/// `crates/omtc-lib/src/lib.rs` — TerminalMessage with msg_type
/// "file_upload_chunk_resp" and base64(body) in `data`), so the
/// `terminal_msg_to_parts` path base64-decodes correctly and the browser
/// receives the same shape it would from omtc itself.
fn build_chunked_offline_reply(
    msg_type: MsgType,
    session_id: &str,
    frame_bytes: &[u8],
) -> Option<Vec<u8>> {
    use base64::Engine;
    use omt_common::proto::v3::{
        FileDownloadStartBody, FileDownloadStartRespBody, FileUploadChunkBody,
        FileUploadChunkRespBody,
    };
    use prost::Message;

    let (_h, body) = decode_frame(frame_bytes).ok()?;
    let err = "device offline".to_string();

    match msg_type {
        MsgType::TypeFileUploadChunk => {
            let req = FileUploadChunkBody::decode(body).ok()?;
            let resp = FileUploadChunkRespBody {
                transfer_id: req.transfer_id.clone(),
                chunk_idx: req.chunk_idx,
                error: err,
                done: false,
            };
            let encoded = resp.encode_to_vec();
            let reply = TerminalMessage {
                msg_type: "file_upload_chunk_resp".to_string(),
                session_id: session_id.to_string(),
                req_id: req.transfer_id,
                data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                ..Default::default()
            };
            let frame = encode_server_msg(&reply);
            if frame.is_empty() {
                None
            } else {
                Some(frame)
            }
        }
        MsgType::TypeFileDownloadStart => {
            let req = FileDownloadStartBody::decode(body).ok()?;
            let resp = FileDownloadStartRespBody {
                transfer_id: req.transfer_id.clone(),
                total_size: 0,
                total_chunks: 0,
                name: String::new(),
                error: err,
                resume_offset: 0,
                window_bytes: 0,
            };
            let encoded = resp.encode_to_vec();
            let reply = TerminalMessage {
                msg_type: "file_download_start_resp".to_string(),
                session_id: session_id.to_string(),
                req_id: req.transfer_id,
                data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                ..Default::default()
            };
            let frame = encode_server_msg(&reply);
            if frame.is_empty() {
                None
            } else {
                Some(frame)
            }
        }
        // TypeFileTransferCancel: no response needed — the browser already
        // gave up. Other chunked types are server→browser only and won't
        // appear on this path.
        _ => None,
    }
}

/// Per-user relay-policy denial for chunked file-transfer ops: answer the
/// browser with a properly-typed *_resp carrying the error, routed by the
/// transfer_id the browser put in the plaintext Header.req_id (the body is
/// E2E ciphertext omts cannot read — unlike [`build_chunked_offline_reply`],
/// this never tries). Returns `None` for types without a typed reply.
fn build_chunked_policy_reply(
    msg_type: MsgType,
    session_id: &str,
    req_id: &str,
    err: &str,
) -> Option<Vec<u8>> {
    use base64::Engine;
    use omt_common::proto::v3::{FileDownloadStartRespBody, FileUploadChunkRespBody};
    use prost::Message;

    match msg_type {
        MsgType::TypeFileUploadChunk => {
            let resp = FileUploadChunkRespBody {
                transfer_id: req_id.to_string(),
                chunk_idx: 0,
                error: err.to_string(),
                done: false,
            };
            let encoded = resp.encode_to_vec();
            let reply = TerminalMessage {
                msg_type: "file_upload_chunk_resp".to_string(),
                session_id: session_id.to_string(),
                req_id: req_id.to_string(),
                data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                ..Default::default()
            };
            let frame = encode_server_msg(&reply);
            (!frame.is_empty()).then_some(frame)
        }
        MsgType::TypeFileDownloadStart => {
            let resp = FileDownloadStartRespBody {
                transfer_id: req_id.to_string(),
                total_size: 0,
                total_chunks: 0,
                name: String::new(),
                error: err.to_string(),
                resume_offset: 0,
                window_bytes: 0,
            };
            let encoded = resp.encode_to_vec();
            let reply = TerminalMessage {
                msg_type: "file_download_start_resp".to_string(),
                session_id: session_id.to_string(),
                req_id: req_id.to_string(),
                data: base64::engine::general_purpose::STANDARD.encode(&encoded),
                ..Default::default()
            };
            let frame = encode_server_msg(&reply);
            (!frame.is_empty()).then_some(frame)
        }
        _ => None,
    }
}

impl RelayHub {
    /// Browser → omts TYPE_P2P_GRANT query (post-E2E-ready re-evaluation,
    /// design record §4). The decision — policy, auth recheck, lease,
    /// metrics, frame — stays in `p2p::evaluate_p2p_grant_reply`; delivery
    /// lives here so `p2p.rs` does not depend on the browser transport
    /// (that cycle is what `deslop-please` reported). A failed enqueue has
    /// the same effect as before: `send_to_browser_conn` unregisters the
    /// viewer, which revokes its P2P state.
    pub(crate) async fn handle_p2p_grant_query(
        &self,
        session_id: &str,
        conn_id: &str,
        device_id: &str,
        store: &omts_storage::Store,
    ) {
        let Some(frame) = self
            .evaluate_p2p_grant_reply(session_id, conn_id, device_id, store)
            .await
        else {
            return;
        };
        let _ = self.send_to_browser_conn(session_id, conn_id, frame);
    }

    pub async fn handle_browser_message(
        &self,
        session_id: &str,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        self.handle_browser_message_for_conn(session_id, "", frame_bytes, store)
            .await;
    }

    pub async fn handle_browser_message_for_conn(
        &self,
        session_id: &str,
        conn_id: &str,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        if let Ok((peek_hdr, body)) = decode_frame(frame_bytes) {
            match MsgType::try_from(peek_hdr.r#type) {
                Ok(MsgType::TypeRelayProbe) => {
                    if peek_hdr.sid == session_id && peek_hdr.kv == 0 && peek_hdr.seq == 0
                        && peek_hdr.sender_id == 0 && body.is_empty()
                    {
                        self.echo_relay_probe(session_id, conn_id, &peek_hdr.req_id);
                    }
                    return;
                }
                Ok(MsgType::TypeObserverHello) => {
                    self.handle_observer_hello(session_id, conn_id, frame_bytes);
                    return;
                }
                Ok(MsgType::TypeObserverAck) => {
                    self.handle_observer_ack(session_id, conn_id, frame_bytes);
                    return;
                }
                _ => {}
            }
        }

        // Special case: signed-meta query from the browser may arrive WITHOUT a
        // device route — it's a DB query, not a PTY control message. Peek at
        // the header first so we don't drop it on "no route".
        if let Ok((peek_hdr, _)) = decode_frame(frame_bytes) {
            if let Ok(MsgType::TypeSignedMetaQuery) = MsgType::try_from(peek_hdr.r#type) {
                self.dispatch_browser_signed_meta_query(session_id, &peek_hdr, frame_bytes, store)
                    .await;
                return;
            }
        }

        let Some((device_id, client_key)) =
            self.resolve_browser_session_route(session_id, store).await
        else {
            tracing::warn!("no route for unknown session {}", session_id);
            return;
        };
        if !self.is_client_connected(&device_id) {
            self.send_offline_status_to_browser(session_id, &device_id);
            return;
        }

        // Parse header for routing/special handling.
        let header = match decode_frame(frame_bytes) {
            Ok((h, _body)) => h,
            Err(_) => {
                // The offline gate above has already run, so a gone device
                // still gets the browser its offline status (qwen review BUG
                // 2). A connected one no longer receives bytes the relay
                // could not classify: the W2-01 list covers every forwarded
                // type, and this used to be the one path around it (codex
                // relay-p3, follow-up).
                super::frame_policy::note_dropped_frame(
                    super::frame_policy::RelayDirection::BrowserToDevice,
                    super::frame_policy::DropReason::Undecodable,
                    format_args!(
                        "session={} conn={} bytes={}",
                        session_id,
                        conn_id,
                        frame_bytes.len()
                    ),
                );
                return;
            }
        };

        let msg_type = MsgType::try_from(header.r#type).unwrap_or(MsgType::TypeInput);

        // issue #16 W2-01: 浏览器 → 设备的「类型 × 会话」名单，默认拒绝。放在
        // 离线闸之后（设备不在线照旧回 offline）、任何副作用之前——被拒的帧
        // 不许再往 sender 绑定表、files_cwd 里写东西。枚举外的类型号按原值
        // 判断，不能沿用上面回落成的 Input。
        if let Err(reason) =
            super::frame_policy::admit_browser_frame(header.r#type, &header, session_id)
        {
            super::frame_policy::note_dropped_frame(
                super::frame_policy::RelayDirection::BrowserToDevice,
                reason,
                format_args!(
                    "session={} conn={} type={}",
                    session_id,
                    conn_id,
                    super::frame_policy::type_label(header.r#type)
                ),
            );
            // gitea#26's p2p_ack outcome counter had its own label for an ack
            // naming another session; the gate now rejects that frame first,
            // so count it there too or the series silently goes flat (codex
            // relay-p3, follow-up).
            if msg_type == MsgType::TypeP2pAck
                && reason == super::frame_policy::DropReason::SidMismatch
            {
                crate::metrics::observe_p2p_ack_frame("downlink", "dropped_sid_mismatch");
            }
            return;
        }

        // #208: learn this conn's viewer sender_id from its ENCRYPTED
        // stream only (kv>0 — the browser knows its id only after AUTH
        // anyway); the broadcast filter maps conns onto omtc-reported
        // per-viewer P2P state through it. A plaintext frame must never
        // seed this table (review: Class B headers are client-forgeable).
        // gitea#26: a TypeP2pAck is exempt from learning entirely — its only
        // well-formed shape is header-only PLAINTEXT (kv=0), so a kv>0 "ack"
        // is malformed and its shape check below rejects it; letting the
        // generic learning gate run first would give that malformed frame a
        // binding side effect (claim any unheld sender id, then push
        // well-formed acks through it).
        if header.sender_id != 0 && header.kv > 0 && msg_type != MsgType::TypeP2pAck {
            self.note_browser_sender_id(session_id, conn_id, header.sender_id);
        }

        match msg_type {
            MsgType::TypeP2pGrant => {
                // Browser → omts grant (re-)query after E2E-ready (the
                // hello-time decision is always "defer", design record §4).
                // Capability is judged from the owning device's live
                // transports (`device_id`), not the session route — see
                // `omtc_p2p_capable`.
                self.handle_p2p_grant_query(session_id, conn_id, &device_id, store)
                    .await;
            }
            MsgType::TypeP2pSignal => {
                // Encrypted negotiation blob → omtc, point-to-point per
                // attempt. The attempt id rides the plaintext header.req_id
                // (the body is E2E ciphertext omts cannot read). A SIGNAL
                // without an attempt id can never have its reply routed,
                // and a kv=0 "SIGNAL" is not a well-formed negotiation
                // frame at all (r3 #2/#14) — drop both before anything
                // downstream (the lease notice) happens.
                if header.req_id.is_empty() || header.kv == 0 {
                    tracing::warn!(
                        "dropping malformed p2p_signal for session={} conn={} (req_id empty: {})",
                        session_id,
                        conn_id,
                        header.req_id.is_empty()
                    );
                    return;
                }
                // r3 #1: this conn must OWN the claimed sender id — a
                // refused claim (already claimed by another conn, or a
                // mid-conn switch) never reaches the negotiation path.
                if !self.note_browser_sender_id(session_id, conn_id, header.sender_id) {
                    tracing::warn!(
                        "dropping p2p_signal for session={} conn={}: sender {} not bound to this conn",
                        session_id,
                        conn_id,
                        header.sender_id
                    );
                    return;
                }
                if !self.p2p_signal_eligible(session_id, conn_id, header.sender_id) {
                    tracing::debug!(
                        "dropping p2p_signal for session={} conn={}: not granted, revoked, or viewer not in relay state",
                        session_id,
                        conn_id
                    );
                    return;
                }
                // §5.6 (#210): precede every forwarded SIGNAL with the lease
                // notice on the SAME device-WS order — this is the one
                // trusted path telling omtc that grant leases (and its
                // local expiry backstop) are in force for this viewer. It
                // cannot ride the grant (browser-bound) or the viewer's
                // own frames (viewer-asserted, not trusted). r3 #2 (fix
                // round): the omtc transport is PINNED FIRST (one cloned
                // sender) and both frames go through it — a same-key
                // reconnect in between can no longer split notice and
                // SIGNAL across epochs — and an undeliverable notice
                // refuses the SIGNAL: negotiating without the lease would
                // leave omtc without its 120 s expiry backstop.
                let Some(device_tx) = self.client_tx_for(&device_id, &client_key) else {
                    tracing::warn!(
                        "p2p lease notice undeliverable for session={} conn={} (no connected transport) — dropping SIGNAL",
                        session_id,
                        conn_id
                    );
                    self.send_offline_status_to_browser(session_id, &device_id);
                    return;
                };
                if !Self::send_p2p_lease_notice_via(&device_tx, session_id, header.sender_id) {
                    tracing::warn!(
                        "p2p lease notice undeliverable for session={} conn={} — dropping SIGNAL (§5.6)",
                        session_id,
                        conn_id
                    );
                    return;
                }
                if self.record_p2p_attempt(session_id, &header.req_id, conn_id)
                    == crate::ws_relay::p2p::P2pAttemptRecord::Conflict
                {
                    tracing::warn!(
                        "dropping p2p_signal for session={} conn={}: attempt id {} owned by another conn",
                        session_id,
                        conn_id,
                        header.req_id
                    );
                    return;
                }
                // The SIGNAL follows the notice on the SAME pinned
                // transport. Offline surfaces to the browser like any
                // other forwarded frame.
                if device_tx
                    .try_send(OutFrame::Binary(frame_bytes.to_vec()))
                    .is_err()
                {
                    self.send_offline_status_to_browser(session_id, &device_id);
                    return;
                }
                // r3 #14: the negotiation counts only after a successful
                // forward — a retried attempt counts exactly once, at its
                // first success.
                if self.mark_p2p_attempt_forwarded(session_id, &header.req_id) {
                    metrics::inc_p2p_negotiation();
                }
            }
            MsgType::TypeResize => {
                // Forward to client AND broadcast to other browsers.
                if !self.forward_to_client_or_notify_offline(
                    session_id,
                    &device_id,
                    &client_key,
                    frame_bytes.to_vec(),
                    false,
                ) {
                    return;
                }
                let _ = self.send_to_browser(session_id, frame_bytes.to_vec());
            }
            MsgType::TypeFilesCwd => {
                // Files tab CWD sync: store and broadcast. The device does
                // not consume the body, but it MUST see the frame: FILES_CWD
                // is E2E-encrypted on the viewer's seq stream, and omtc's
                // contiguous receive gate parks every later frame behind a
                // missing seq (RECV_SKIP_ABANDON = 120 s). Swallowing it here
                // turns one directory change into a hole that stalls every
                // following file-transfer chunk and terminal input.
                // Frozen routes have no live device stream to keep
                // contiguous, so they skip the hop.
                if !self.route_is_frozen(session_id) {
                    let _ = self.forward_to_client_or_notify_offline(
                        session_id,
                        &device_id,
                        &client_key,
                        frame_bytes.to_vec(),
                        false,
                    );
                }
                if let Ok((_h, body)) = decode_frame(frame_bytes) {
                    if let Ok(cwd) = std::str::from_utf8(body) {
                        if !cwd.is_empty() {
                            let mut inner = self.inner.write().unwrap();
                            inner
                                .files_cwd
                                .insert(session_id.to_string(), cwd.to_string());
                        }
                    }
                }
                let _ = self.send_to_browser(session_id, frame_bytes.to_vec());
            }
            MsgType::TypeAuth | MsgType::TypeRekey => {
                // E2E control messages: relay to client. Frozen routes
                // (dead rows) allow exactly this handshake — the cached
                // last page is served only after a fresh AUTH (codex P1-1).
                let _ = self.forward_to_client_or_notify_offline(
                    session_id,
                    &device_id,
                    &client_key,
                    frame_bytes.to_vec(),
                    true,
                );
            }
            MsgType::TypeReconcile => {
                // Spec §6.1: TypeReconcile is device→server only. A browser-
                // originated one is either a bug or an attempt to forge a
                // session list. Drop with warning instead of relaying.
                tracing::warn!(
                    "browser sent TypeReconcile for session={}; rejecting (spec §6.1 direction rule)",
                    session_id
                );
            }
            MsgType::TypeP2pAck => {
                // Batch 3b: the viewer's downlink flow-control ack —
                // header-only Class B, forwarded to the owning omtc, which
                // validates it against its per-viewer unacked log. omts's
                // job is attribution and shape: the ack must be header-only
                // (kv=0, empty body — a body would smuggle unencrypted
                // content through a Class B type) and the claimed sender id
                // must ALREADY be bound to this conn (learned from its
                // ENCRYPTED stream, like every other attribution check). An
                // ack can never CREATE a binding: a forged sender id would
                // let one viewer falsely advance another viewer's
                // watermark, i.e. silently drop that viewer's buffered
                // frames. Sender 0 acks name no stream — meaningless.
                let well_formed = omt_common::proto::decode_frame_parts(frame_bytes)
                    .map(|(h, _, body)| h.kv == 0 && body.is_empty())
                    .unwrap_or(false);
                if !well_formed {
                    crate::metrics::observe_p2p_ack_frame("downlink", "dropped_shape");
                    tracing::warn!(
                        "dropping malformed p2p_ack for session={} conn={} sender={}",
                        session_id,
                        conn_id,
                        header.sender_id
                    );
                    return;
                }
                // gitea#26: the ack must name THIS session. omts validates the
                // sender binding against the WS's session, but omtc consumes
                // the ack against the header's sid — a mismatched sid would
                // let a viewer of session A advance the watermark of any
                // viewer on another session of the same device (Class B has
                // no E2E binding; sid is the only join key).
                // An ack naming another session never gets this far: the
                // W2-01 gate rejects it and counts `dropped_sid_mismatch`
                // itself (see the gate's Err branch above).
                if header.sender_id == 0
                    || self.browser_bound_sender_id(session_id, conn_id) != Some(header.sender_id)
                {
                    crate::metrics::observe_p2p_ack_frame("downlink", "dropped_unattributed");
                    tracing::warn!(
                        "dropping unattributed p2p_ack for session={} conn={} sender={}",
                        session_id,
                        conn_id,
                        header.sender_id
                    );
                    return;
                }
                crate::metrics::observe_p2p_ack_frame("downlink", "forwarded");
                let _ = self.forward_to_client_or_notify_offline(
                    session_id,
                    &device_id,
                    &client_key,
                    frame_bytes.to_vec(),
                    false,
                );
            }
            MsgType::TypeP2pState => {
                // #208 review: TYPE_P2P_STATE is omtc→omts (and omts→omtc
                // revocation) only. A browser-authored one would be a forged
                // revoke/fallback command aimed at omtc — drop loudly.
                tracing::warn!(
                    "browser sent TypeP2pState for session={}; rejecting (state is device/server-authored)",
                    session_id
                );
            }
            _ => {
                // Per-user file-transfer relay policy (see crate::file_relay):
                // deny or shape the DATA frames before they cost omts
                // bandwidth. P2P-direct traffic never reaches this arm.
                // TypeFileTransferCancel stays ungated (tiny, and the browser
                // is giving up anyway).
                if matches!(
                    msg_type,
                    MsgType::TypeFileUploadChunk | MsgType::TypeFileDownloadStart
                ) {
                    // gitea#24 S3 (codex review): budget admission BEFORE the
                    // token bucket — a frame refused for budget never touches
                    // the bucket, so refused frames cannot accumulate
                    // time-debt that outlives the queue. Every path below
                    // releases the reservation unless the spawned task took
                    // it over.
                    let Some(reservation) = self
                        .file_gate
                        .try_reserve_queued(session_id, frame_bytes.len() as u64)
                    else {
                        tracing::info!(
                            "file transfer frame REFUSED (queued budget exhausted, bytes or frames): session={} type={:?}",
                            session_id,
                            msg_type
                        );
                        let reply = build_chunked_policy_reply(
                            msg_type,
                            session_id,
                            &header.req_id,
                            "file relay queue limit reached; slow down or retry later",
                        );
                        if let Some(frame) = reply {
                            let _ = self.send_to_browser(session_id, frame);
                        }
                        return;
                    };
                    match self
                        .file_gate
                        .check(store, session_id, frame_bytes.len() as u64)
                        .await
                    {
                        crate::file_relay::GateVerdict::Denied => {
                            tracing::info!(
                                "file transfer denied by relay policy: session={} type={:?}",
                                session_id,
                                msg_type
                            );
                            let reply = build_chunked_policy_reply(
                                msg_type,
                                session_id,
                                &header.req_id,
                                "file transfer over relay is not allowed for this account",
                            );
                            if let Some(frame) = reply {
                                let _ = self.send_to_browser(session_id, frame);
                            }
                            return;
                        }
                        crate::file_relay::GateVerdict::Throttle(delay) => {
                            if self.spawn_delayed_to_client(
                                session_id,
                                &device_id,
                                &client_key,
                                frame_bytes.to_vec(),
                                delay,
                                reservation,
                            ) {
                                return;
                            }
                            // No self-arc (plain-new test hub): forward now.
                        }
                        crate::file_relay::GateVerdict::Allowed => {}
                    }
                }
                // Everything else the direction policy lets through (input, create,
                // refresh, file_ops, file-transfer chunks, own-session kill): forward to
                // client only if the device is actually connected. Otherwise tell the
                // browser the session is offline instead of dropping the frame on the floor.
                // Frozen routes (dead rows) pass ONLY the refresh request
                // through here — the cached-page read (codex P1-1); every
                // other type on such a route is refused at the choke point.
                if self.forward_to_client_or_notify_offline(
                    session_id,
                    &device_id,
                    &client_key,
                    frame_bytes.to_vec(),
                    msg_type == MsgType::TypeRefresh,
                ) {
                    return;
                }
                tracing::debug!(
                    "browser→client {:?} for session={} dropped: device {} offline",
                    msg_type,
                    session_id,
                    device_id
                );
                // For chunked file transfer ops, the browser tracks state
                // per transfer_id and won't recognize a generic
                // status:"offline" message — its awaited Promise would
                // hang for 30s until the per-chunk watchdog fires.
                // Synthesize a properly-typed *_resp body so the browser's
                // _handleChunkedTransferMessage routes it immediately.
                if let Some(extra) = build_chunked_offline_reply(msg_type, session_id, frame_bytes)
                {
                    let _ = self.send_to_browser(session_id, extra);
                }
            }
        }
    }

    async fn dispatch_browser_signed_meta_query(
        &self,
        session_id: &str,
        header: &omt_common::proto::Header,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        use prost::Message;
        let (_h, body) = match decode_frame(frame_bytes) {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("signed_meta_query (browser): decode frame failed: {}", e);
                return;
            }
        };
        let req = match omt_common::proto::v3::SignedMetaQueryBody::decode(body) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("signed_meta_query (browser): decode body failed: {}", e);
                return;
            }
        };
        let reply = match store.get_terminal_session_unscoped(session_id).await {
            Ok(session) => {
                crate::handler_signed_meta::handle_query_for_user(store, &session.user_id, &req)
                    .await
            }
            Err(_) => {
                tracing::warn!(
                    "signed_meta_query (browser): unknown session={}",
                    session_id
                );
                omt_common::proto::v3::SignedMetaQueryReplyBody {
                    entries: Vec::new(),
                }
            }
        };
        let reply_body = reply.encode_to_vec();
        let reply_hdr = omt_common::proto::Header {
            sid: header.sid.clone(),
            r#type: MsgType::TypeSignedMetaQueryReply as i32,
            req_id: header.req_id.clone(),
            ..Default::default()
        };
        if let Ok(reply_frame) = omt_common::proto::encode_frame(&reply_hdr, &reply_body) {
            let _ = self.send_to_browser(session_id, reply_frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_relay::test_support::*;

    #[tokio::test]
    async fn browser_signed_meta_query_is_user_scoped() {
        use omt_common::proto::v3::{MsgType, SignedMetaQueryBody, SignedMetaQueryReplyBody};
        use omt_common::proto::{decode_frame, encode_frame, Header};
        use omts_storage::signed_meta::SignedMetaRow;
        use prost::Message;

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session_for_user(&store, "user-a", "dev-a", "sess-a", "running").await;
        seed_device_and_session_for_user(&store, "user-b", "dev-b", "sess-b", "running").await;
        for (sid, value) in [("sess-a", b"a".as_slice()), ("sess-b", b"b".as_slice())] {
            store
                .signed_meta_upsert_if_newer(&SignedMetaRow {
                    scope: "session".into(),
                    scope_id: sid.into(),
                    field: "name".into(),
                    value: value.to_vec(),
                    rev: 1,
                    issued_at: 100,
                    signer_fp: "SHA256:x".into(),
                    sig: vec![0; 64],
                })
                .await
                .unwrap();
        }
        let (_conn, mut browser_rx) = hub.register_browser_as_user("sess-a", "user-a");

        let body = SignedMetaQueryBody {
            scope: "session".into(),
            scope_id: String::new(),
        };
        let header = Header {
            sid: "sess-a".into(),
            r#type: MsgType::TypeSignedMetaQuery as i32,
            req_id: "q1".into(),
            ..Default::default()
        };
        let frame = encode_frame(&header, &body.encode_to_vec()).unwrap();

        hub.handle_browser_message("sess-a", &frame, &store).await;

        let reply_frame = browser_rx
            .try_recv()
            .expect("browser should receive query reply");
        let (reply_header, reply_body) = decode_frame(&reply_frame).unwrap();
        assert_eq!(
            reply_header.r#type,
            MsgType::TypeSignedMetaQueryReply as i32
        );
        assert_eq!(reply_header.req_id, "q1");
        let reply = SignedMetaQueryReplyBody::decode(reply_body).unwrap();
        assert_eq!(reply.entries.len(), 1);
        assert_eq!(reply.entries[0].scope_id, "sess-a");
        assert_eq!(reply.entries[0].value, b"a");
    }

    /// BUG 2 (parse-failure fallback bypasses offline gate): if the browser
    /// sends garbage we can't decode, we must still honor the offline gate:
    /// when the device is gone, surface status=offline to the browser instead
    /// of silently sending the garbage on.
    #[tokio::test]
    async fn browser_garbage_frame_surfaces_offline_when_device_gone() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        // Route exists but no client is registered for the device.
        hub.set_session_route("sess1", "dev-ghost", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess1");

        // Send an undecodable frame (truncated / bad header).
        hub.handle_browser_message("sess1", &[0xFF, 0xFF, 0xFF, 0xFF], &store)
            .await;

        // Browser should have received an offline status frame.
        let of = browser_rx
            .try_recv()
            .expect("browser should get an offline status frame");
        let msg = omt_common::proto::frame_to_terminal_msg(&of).expect("decode reply");
        assert_eq!(msg.msg_type, "status");
        assert_eq!(msg.status, "offline");
        assert_eq!(msg.session_id, "sess1");
    }

    /// BUG 2 companion: same garbage frame, but the device IS connected.
    /// The relay drops it and counts it (issue #16: a frame whose header
    /// cannot be decoded used to be forwarded as-is, the one path around the
    /// W2-01 list) — and the browser gets no offline status, since it is not.
    #[tokio::test]
    async fn browser_garbage_frame_dropped_when_device_connected() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess1");

        let garbage = vec![0xFF, 0xFF, 0xFF, 0xFF];
        hub.handle_browser_message("sess1", &garbage, &store).await;

        assert!(
            client_rx.try_recv().is_err(),
            "client must not receive a frame the relay could not classify"
        );
        assert!(
            browser_rx.try_recv().is_err(),
            "browser should not get an offline frame when device is connected"
        );
        let rendered = crate::metrics::render();
        assert!(rendered.contains(
            "\nomt_relay_frames_dropped_total{direction=\"browser_to_device\",reason=\"undecodable\"} "
        ));
    }

    /// gitea#26's outcome series for p2p_ack keeps its own label when the ack
    /// names another session, although the W2-01 gate is what rejects it now
    /// (issue #16, codex relay-p3 follow-up).
    #[tokio::test]
    async fn p2p_ack_naming_another_session_counts_in_its_own_series() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (_conn, _browser_rx) = hub.register_browser("sess1");

        let ack = forge_seq_frame(omt_common::proto::v3::MsgType::TypeP2pAck, "sess-other", 1, b"");
        hub.handle_browser_message("sess1", &ack, &store).await;

        assert!(client_rx.try_recv().is_err(), "the ack must not be forwarded");
        let rendered = crate::metrics::render();
        assert!(rendered.contains(
            "\nomt_p2p_ack_frames_total{direction=\"downlink\",result=\"dropped_sid_mismatch\"} "
        ));
    }

    #[tokio::test]
    async fn browser_refresh_rebuilds_missing_route_to_connected_client() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess1", "running").await;
        let mut client_rx = hub.register_client("dev1", "key-live", "127.0.0.1", "3.39.9", "linux");

        // REFRESH is an E2E data frame on the wire (omta sends it encrypted,
        // omtc refuses it plaintext); the direction policy drops a kv=0 one
        // before the route rebuild (issue #16 W2-01).
        let refresh = forge_seq_frame(omt_common::proto::v3::MsgType::TypeRefresh, "sess1", 1, b"");
        hub.handle_browser_message("sess1", &refresh, &store).await;

        let forwarded = client_rx
            .try_recv()
            .expect("refresh should be forwarded after route rebuild");
        assert_eq!(forwarded, OutFrame::Binary(refresh));
        let (device_id, client_key) = hub.get_session_route("sess1");
        assert_eq!(device_id, "dev1");
        assert_eq!(client_key, "key-live");
    }

    #[tokio::test]
    async fn browser_refresh_without_route_reports_offline_when_device_disconnected() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess1", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess1");

        let refresh = forge_relay_frame(omt_common::proto::v3::MsgType::TypeRefresh, "sess1", b"");
        hub.handle_browser_message("sess1", &refresh, &store).await;

        let of = browser_rx
            .try_recv()
            .expect("browser should get an offline status frame");
        let msg = omt_common::proto::frame_to_terminal_msg(&of).expect("decode reply");
        assert_eq!(msg.msg_type, "status");
        assert_eq!(msg.status, "offline");
        assert_eq!(msg.session_id, "sess1");
    }

    /// #210 r3 #1/#2/#14: the SIGNAL arm binds the conn to its claimed
    /// sender, delivers the lease notice BEFORE the SIGNAL on the exact
    /// omtc epoch, and forwards only then.
    #[tokio::test]
    async fn p2p_signal_notice_precedes_forward_and_binds_sender() {
        use omt_common::proto::v3::MsgType;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess-sig", "dev1", "key1");
        let (conn, mut browser_rx) = hub.register_browser("sess-sig");
        hub.set_p2p_grant("sess-sig", &conn);

        let signal = p2p_signal_frame("sess-sig", 7, "att-1");
        hub.handle_browser_message_for_conn("sess-sig", &conn, &signal, &store)
            .await;

        let notice = client_rx.try_recv().expect("lease notice precedes SIGNAL");
        let notice_bytes = match notice {
            OutFrame::Binary(b) => b,
            other => panic!("unexpected frame: {other:?}"),
        };
        let (h, body) = omt_common::proto::decode_frame(&notice_bytes).unwrap();
        assert_eq!(h.r#type, MsgType::TypeP2pState as i32);
        assert_eq!(h.status, "lease");
        assert_eq!(h.sender_id, 7);
        assert!(body.is_empty(), "lease notice is Class B header-only");

        let forwarded = client_rx.try_recv().expect("SIGNAL forwarded to omtc");
        assert_eq!(forwarded, OutFrame::Binary(signal), "exact forward");
        assert!(
            client_rx.try_recv().is_err(),
            "exactly two frames on the device leg"
        );
        assert!(
            browser_rx.try_recv().is_err(),
            "the SIGNAL is not echoed to the viewer leg"
        );
    }

    /// r3 #1: a conn whose sender claim is refused (already bound to
    /// another conn) must not reach the negotiation path at all — no lease
    /// notice, no forward.
    #[tokio::test]
    async fn p2p_signal_with_forged_sender_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess-sig", "dev1", "key1");
        let (conn_a, _rx_a) = hub.register_browser("sess-sig");
        let (conn_b, _rx_b) = hub.register_browser("sess-sig");
        hub.set_p2p_grant("sess-sig", &conn_a);
        hub.set_p2p_grant("sess-sig", &conn_b);
        hub.note_browser_sender_id("sess-sig", &conn_a, 7);

        let signal = p2p_signal_frame("sess-sig", 7, "att-1");
        hub.handle_browser_message_for_conn("sess-sig", &conn_b, &signal, &store)
            .await;

        assert!(
            client_rx.try_recv().is_err(),
            "forged-sender SIGNAL must produce no device-leg traffic"
        );
    }

    /// r3 #2: an undeliverable lease notice (device queue full) refuses the
    /// SIGNAL — omtc must never negotiate without its local expiry backstop.
    #[tokio::test]
    async fn p2p_signal_is_refused_when_the_lease_notice_cannot_be_queued() {
        use omt_common::proto::v3::MsgType;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub
            .register_client_with_protocol("dev1", "key1", "127.0.0.1", "3.13.1", "linux", "3.29.0")
            .0;
        hub.set_session_route("sess-sig", "dev1", "key1");
        let (conn, _rx) = hub.register_browser("sess-sig");
        hub.set_p2p_grant("sess-sig", &conn);
        hub.note_browser_sender_id("sess-sig", &conn, 7);

        // Fill the 64-slot device queue; the notice can no longer be queued.
        for _ in 0..64 {
            hub.send_to_client_exact("dev1", "key1", vec![0u8; 16])
                .expect("filler enqueue");
        }

        let signal = p2p_signal_frame("sess-sig", 7, "att-1");
        hub.handle_browser_message_for_conn("sess-sig", &conn, &signal, &store)
            .await;

        let mut saw_notice = false;
        let mut saw_signal = false;
        while let Ok(frame) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = frame {
                if let Ok((h, _)) = omt_common::proto::decode_frame(&b) {
                    if h.r#type == MsgType::TypeP2pState as i32 && h.status == "lease" {
                        saw_notice = true;
                    }
                }
                if b == signal {
                    saw_signal = true;
                }
            }
        }
        assert!(!saw_notice, "queue was full — no notice could be queued");
        assert!(
            !saw_signal,
            "an undeliverable notice must refuse the SIGNAL"
        );
    }

    fn p2p_signal_frame(sid: &str, sender: u32, req_id: &str) -> Vec<u8> {
        use omt_common::proto::v3::MsgType;
        let header = omt_common::proto::Header {
            sid: sid.to_string(),
            r#type: MsgType::TypeP2pSignal as i32,
            kv: 1,
            sender_id: sender,
            req_id: req_id.to_string(),
            ..Default::default()
        };
        omt_common::proto::encode_frame(&header, b"ciphertext").unwrap()
    }

    fn p2p_ack_frame(sid: &str, sender: u32, body: &[u8], kv: u32) -> Vec<u8> {
        use omt_common::proto::v3::MsgType;
        let header = omt_common::proto::Header {
            sid: sid.to_string(),
            r#type: MsgType::TypeP2pAck as i32,
            kv,
            sender_id: sender,
            seq: 41,
            ..Default::default()
        };
        omt_common::proto::encode_frame(&header, body).unwrap()
    }

    // Batch 3b: a well-formed ack from a conn whose ENCRYPTED stream bound
    // the claimed sender id is forwarded to the owning omtc (which validates
    // it against the per-viewer unacked log).
    #[tokio::test]
    async fn p2p_ack_from_bound_conn_is_forwarded() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-ack", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser_verified("sess-ack", "u1", "user", 0);
        hub.note_browser_sender_id("sess-ack", &conn, 7);

        let ack = p2p_ack_frame("sess-ack", 7, b"", 0);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &ack, &store)
            .await;
        assert_eq!(
            client_rx.try_recv().expect("bound ack must be forwarded"),
            OutFrame::Binary(ack)
        );
    }

    /// gitea#26: an ack must name THIS session. omts validates the sender
    /// binding against the WS's session but omtc consumes the ack against
    /// the header's sid — a mismatched sid would let a viewer of one session
    /// advance any viewer's watermark on another session of the same device.
    #[tokio::test]
    async fn p2p_ack_with_foreign_sid_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-a", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser_verified("sess-a", "u1", "user", 0);
        hub.note_browser_sender_id("sess-a", &conn, 7);

        let forged = p2p_ack_frame("sess-b", 7, b"", 0);
        hub.handle_browser_message_for_conn("sess-a", &conn, &forged, &store)
            .await;
        assert!(
            client_rx.try_recv().is_err(),
            "an ack naming another session's sid must never be forwarded"
        );
    }

    /// gitea#26: a malformed (kv>0) ack must not create a binding side
    /// effect on its way to the shape rejection — otherwise a conn could
    /// claim any unheld sender id with a kv>0 frame and then push
    /// well-formed acks through the binding.
    #[tokio::test]
    async fn malformed_p2p_ack_never_binds_the_sender() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-ack", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser_verified("sess-ack", "u1", "user", 0);

        // Phase 1: a kv>0 "ack" claiming sender 7 — dropped for shape, and
        // the learning gate must NOT have bound 7 to this conn.
        let malformed = p2p_ack_frame("sess-ack", 7, b"", 1);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &malformed, &store)
            .await;
        assert!(client_rx.try_recv().is_err());
        assert_ne!(
            hub.browser_bound_sender_id("sess-ack", &conn),
            Some(7),
            "a malformed ack must not create a binding side effect"
        );

        // Phase 2: a now well-formed ack from the same conn naming sender 7
        // must still be unattributed — the binding never existed.
        let well_formed = p2p_ack_frame("sess-ack", 7, b"", 0);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &well_formed, &store)
            .await;
        assert!(
            client_rx.try_recv().is_err(),
            "the well-formed follow-up must not ride a binding the malformed frame created"
        );
    }

    // An ack claiming a sender id the conn never proved on its encrypted
    // stream is dropped: releasing another viewer's buffer would be a silent
    // data-loss primitive. An ack can never CREATE a binding.
    #[tokio::test]
    async fn p2p_ack_with_foreign_or_unbound_sender_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-ack", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser_verified("sess-ack", "u1", "user", 0);
        hub.note_browser_sender_id("sess-ack", &conn, 7);

        // Foreign id (never bound to any conn).
        let forged = p2p_ack_frame("sess-ack", 9, b"", 0);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &forged, &store)
            .await;
        // Sender 0 names no stream.
        let zero = p2p_ack_frame("sess-ack", 0, b"", 0);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &zero, &store)
            .await;
        assert!(
            client_rx.try_recv().is_err(),
            "forged / unattributed acks must not reach omtc"
        );
    }

    // Shape gate: acks are header-only Class B — a body smuggles unencrypted
    // content through a type whose contract is "empty body", and kv>0 breaks
    // the header-only rule. Both are dropped even from a bound conn.
    #[tokio::test]
    async fn p2p_ack_with_body_or_kv_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-ack", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser_verified("sess-ack", "u1", "user", 0);
        hub.note_browser_sender_id("sess-ack", &conn, 7);

        let with_body = p2p_ack_frame("sess-ack", 7, b"smuggled", 0);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &with_body, &store)
            .await;
        let with_kv = p2p_ack_frame("sess-ack", 7, b"", 1);
        hub.handle_browser_message_for_conn("sess-ack", &conn, &with_kv, &store)
            .await;
        assert!(
            client_rx.try_recv().is_err(),
            "malformed ack shapes must not reach omtc"
        );
    }

    // FILES_CWD is a browser→browser sync frame, but it shares the viewer's
    // E2E seq stream. omtc's contiguous receive gate parks every later frame
    // behind a missing seq (RECV_SKIP_ABANDON = 120 s), so omts must deliver
    // the frame to the device as well — otherwise one directory change in
    // the Files tab silently stalls uploads and terminal input.
    #[tokio::test]
    async fn files_cwd_reaches_device_and_browsers() {
        use omt_common::proto::v3::MsgType;
        use omt_common::proto::{encode_frame, Header};

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.39.9", "linux");
        hub.set_session_route("sess-cwd", "dev1", "key1");
        let (conn, mut browser_rx) = hub.register_browser_verified("sess-cwd", "u1", "user", 0);

        let header = Header {
            sid: "sess-cwd".to_string(),
            r#type: MsgType::TypeFilesCwd as i32,
            kv: 1,
            sender_id: 7,
            seq: 4,
            ..Default::default()
        };
        let frame = encode_frame(&header, b"/tmp/cwd").expect("encode frame");
        hub.handle_browser_message_for_conn("sess-cwd", &conn, &frame, &store)
            .await;

        assert_eq!(
            client_rx.try_recv().expect("files_cwd must reach the device"),
            OutFrame::Binary(frame.clone()),
            "the device must see this seq to keep its contiguous receive gate whole"
        );
        assert_eq!(
            browser_rx.try_recv().expect("observers must still get the cwd sync"),
            frame
        );
    }

    #[test]
    fn chunked_file_msgtypes_have_expected_discriminants() {
        use omt_common::proto::v3::MsgType;
        assert_eq!(MsgType::TypeFileUploadChunk as i32, 38);
        assert_eq!(MsgType::TypeFileUploadChunkResp as i32, 39);
        assert_eq!(MsgType::TypeFileDownloadStart as i32, 40);
        assert_eq!(MsgType::TypeFileDownloadStartResp as i32, 41);
        assert_eq!(MsgType::TypeFileDownloadChunk as i32, 42);
        assert_eq!(MsgType::TypeFileTransferCancel as i32, 43);
    }

    #[test]
    fn offline_device_chunked_upload_returns_typed_error() {
        use omt_common::proto::v3::{FileUploadChunkBody, FileUploadChunkRespBody, MsgType};
        use omt_common::proto::{encode_frame, Header};
        use prost::Message;

        // Construct a TYPE_FILE_UPLOAD_CHUNK frame as the browser would.
        let body = FileUploadChunkBody {
            write_in_place: false,
            transfer_id: "xfer-abc".to_string(),
            chunk_idx: 7,
            is_final: false,
            total_size: 0,
            name: String::new(),
            path: String::new(),
            data: vec![1, 2, 3],
        };
        let header = Header {
            sid: "sess-1".to_string(),
            r#type: MsgType::TypeFileUploadChunk as i32,
            ..Default::default()
        };
        let frame = encode_frame(&header, &body.encode_to_vec()).expect("encode frame");

        // Synthesize the offline reply.
        let reply_frame =
            build_chunked_offline_reply(MsgType::TypeFileUploadChunk, "sess-1", &frame)
                .expect("offline reply must be produced for upload chunk");

        // Decode reply frame directly. frame_to_terminal_msg falls through to
        // the lossy-UTF-8 default arm for chunked types (handled via base64
        // round-trip on the wire instead), so we read the header + body
        // through decode_frame and verify wire shape there.
        let (h, body) = decode_frame(&reply_frame).expect("decode reply frame");
        assert_eq!(h.r#type, MsgType::TypeFileUploadChunkResp as i32);
        assert_eq!(h.sid, "sess-1");
        assert_eq!(h.req_id, "xfer-abc");

        let resp =
            FileUploadChunkRespBody::decode(body).expect("body decodes as FileUploadChunkRespBody");
        assert_eq!(resp.transfer_id, "xfer-abc");
        assert_eq!(resp.chunk_idx, 7);
        assert_eq!(resp.error, "device offline");
        assert!(!resp.done);
    }

    #[test]
    fn offline_device_chunked_download_start_returns_typed_error() {
        use omt_common::proto::v3::{FileDownloadStartBody, FileDownloadStartRespBody, MsgType};
        use omt_common::proto::{encode_frame, Header};
        use prost::Message;

        let body = FileDownloadStartBody {
            transfer_id: "dl-xyz".to_string(),
            path: "/tmp/foo".to_string(),
            ..Default::default()
        };
        let header = Header {
            sid: "sess-2".to_string(),
            r#type: MsgType::TypeFileDownloadStart as i32,
            ..Default::default()
        };
        let frame = encode_frame(&header, &body.encode_to_vec()).expect("encode frame");

        let reply_frame =
            build_chunked_offline_reply(MsgType::TypeFileDownloadStart, "sess-2", &frame)
                .expect("offline reply must be produced for download start");

        let (h, body) = decode_frame(&reply_frame).expect("decode reply frame");
        assert_eq!(h.r#type, MsgType::TypeFileDownloadStartResp as i32);
        assert_eq!(h.sid, "sess-2");
        assert_eq!(h.req_id, "dl-xyz");

        let resp = FileDownloadStartRespBody::decode(body)
            .expect("body decodes as FileDownloadStartRespBody");
        assert_eq!(resp.transfer_id, "dl-xyz");
        assert_eq!(resp.error, "device offline");
        assert_eq!(resp.total_size, 0);
        assert_eq!(resp.total_chunks, 0);
    }

    #[test]
    fn offline_device_chunked_cancel_no_reply() {
        // TypeFileTransferCancel: browser already gave up — no reply needed.
        use omt_common::proto::v3::{FileTransferCancelBody, MsgType};
        use omt_common::proto::{encode_frame, Header};
        use prost::Message;

        let body = FileTransferCancelBody {
            transfer_id: "x".to_string(),
            reason: "user".to_string(),
            acked_bytes: 0,
        };
        let header = Header {
            sid: "s".to_string(),
            r#type: MsgType::TypeFileTransferCancel as i32,
            ..Default::default()
        };
        let frame = encode_frame(&header, &body.encode_to_vec()).expect("encode frame");

        assert!(
            build_chunked_offline_reply(MsgType::TypeFileTransferCancel, "s", &frame).is_none(),
            "cancel must not produce an offline reply"
        );
    }

    /// issue #16 W2-06: under a low bps policy every upload chunk parks a
    /// task. Past the per-session frame cap the relay refuses the frame with
    /// the typed error reply instead of parking another task.
    #[tokio::test]
    async fn upload_chunks_past_the_frame_cap_are_refused_with_a_typed_error() {
        use omt_common::proto::v3::{FileUploadChunkBody, FileUploadChunkRespBody, MsgType};
        use omt_common::proto::{decode_frame, encode_frame, Header};
        use prost::Message;

        // Production constructor: the delayed forward needs the self-Arc to
        // park a task (a plain hub forwards immediately).
        let hub = RelayHub::new_arc();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-cap", "running").await;
        // 1 B/s: every chunk is over budget and gets parked.
        store
            .set_config(
                crate::file_relay::CONFIG_KEY_FILE_TRANSFER_RELAY_BPS,
                "1",
            )
            .await
            .expect("set relay bps");
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-cap", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess-cap");

        const SENT: u32 = 300;
        const QUEUE_LIMIT_ERROR: &str = "file relay queue limit reached; slow down or retry later";
        let mut refused = 0usize;
        for chunk_idx in 0..SENT {
            let header = Header {
                sid: "sess-cap".to_string(),
                r#type: MsgType::TypeFileUploadChunk as i32,
                kv: 1,
                seq: chunk_idx as u64 + 1,
                req_id: "xfer-1".to_string(),
                ..Default::default()
            };
            let body = FileUploadChunkBody {
                transfer_id: "xfer-1".to_string(),
                chunk_idx,
                data: vec![0xAB; 16],
                ..Default::default()
            };
            let frame = encode_frame(&header, &body.encode_to_vec()).unwrap();
            hub.handle_browser_message("sess-cap", &frame, &store)
                .await;

            while let Ok(reply) = browser_rx.try_recv() {
                let (h, body) = decode_frame(&reply).expect("decode reply");
                assert_eq!(h.r#type, MsgType::TypeFileUploadChunkResp as i32);
                assert_eq!(h.req_id, "xfer-1", "the reply names the transfer");
                let resp = FileUploadChunkRespBody::decode(body).expect("chunk resp body");
                assert_eq!(resp.transfer_id, "xfer-1");
                assert_eq!(resp.error, QUEUE_LIMIT_ERROR);
                refused += 1;
            }
        }
        assert_eq!(
            refused,
            (SENT - 256) as usize,
            "exactly the chunks past the per-session frame cap are refused"
        );
        assert!(
            client_rx.try_recv().is_err(),
            "at 1 B/s nothing is delivered while the chunks are parked"
        );
    }
}
