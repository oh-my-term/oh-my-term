//! omtc-to-server frame dispatch: the device-ownership relay gate, session
//! status/claim/reconcile handling, and signed-meta put/query dispatch.

use super::hub::UNBOUND_CONN_EPOCH;
use super::*;

impl RelayHub {
    // Message handling (called from read pumps — these take &Arc<omts_storage::Store>)

    /// Route an omtc SIGNAL reply to the conn that initiated the attempt.
    /// Returns false when the attempt is unknown/expired (frame dropped).
    ///
    /// The attempt lookup stays in `p2p` (`p2p_reply_conn`); delivery lives
    /// here because `send_to_browser_conn` unregisters the viewer when the
    /// enqueue fails, which re-enters the P2P revocation path. Keeping that
    /// call out of `p2p.rs` breaks the `p2p ↔ browsers` module cycle without
    /// touching the lock protocol.
    pub(crate) fn route_p2p_signal_reply(
        &self,
        session_id: &str,
        attempt: &str,
        frame: &[u8],
    ) -> bool {
        let Some(conn_id) = self.p2p_reply_conn(session_id, attempt) else {
            return false;
        };
        self.send_to_browser_conn(session_id, &conn_id, frame.to_vec())
            .is_ok()
    }

    /// One session-list read made while handling a reconcile frame. `Err`
    /// means the server learned nothing about the device's sessions, and
    /// the caller must stop: the reads used to fall back to an empty list,
    /// which reads as "every reported id was hard-deleted" — the orphan-kill
    /// path then killed the live PTYs of an honest device on a transient
    /// database error.
    async fn read_reconcile_rows(
        &self,
        store: &omts_storage::Store,
        device_id: &str,
        after_storage: bool,
    ) -> Result<Vec<omt_common::models::TerminalSession>, omts_storage::StorageError> {
        #[cfg(not(test))]
        let _ = after_storage;
        #[cfg(test)]
        if self.reconcile_fail_reads.lock().unwrap()[usize::from(after_storage)] {
            return Err(omts_storage::StorageError::QueryFailed(
                "injected read failure (test)".to_string(),
            ));
        }
        store.list_terminal_sessions_by_device(device_id).await
    }

    /// Forward a frame from omtc to the browser(s) viewing `sid`, but only if
    /// the sending device actually owns that session. Centralising the gate
    /// keeps every relayed `MsgType` from regressing whenever a new variant
    /// is added — the historic IDOR (Vuln #1) was that several variants opted
    /// into the bare `send_to_browser` call without the ownership check that
    /// `TypeStatus` and `TypeClaim` enforced inline.
    ///
    /// Hot path for `TypeOutput` etc.: consult the in-memory route map first
    /// (RwLock read, no I/O). The route map's `device_id` is set by routes
    /// that already gated against the SQLite-backed session row (terminal
    /// session creation HTTP handler, `TypeClaim` arm, `TypeReconcile`
    /// arm), so a route hit is sufficient evidence of ownership. SQLite is
    /// only consulted when no route is yet present — covers race windows
    /// like an early frame arriving before the route has been populated.
    async fn relay_to_browser_if_owner(
        &self,
        device_id: &str,
        msg_type: MsgType,
        sid: &str,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) -> bool {
        if sid.is_empty() {
            tracing::warn!(
                "dropping {:?} from device={} with empty session id",
                msg_type,
                device_id
            );
            return false;
        }
        let (route_device, _route_key) = self.get_session_route(sid);
        if !route_device.is_empty() {
            if route_device == device_id {
                let _ = self.send_to_browser(sid, frame_bytes.to_vec());
                return true;
            } else {
                tracing::warn!(
                    "dropping {:?} for session={} from device={} (route owned by device={})",
                    msg_type,
                    sid,
                    device_id,
                    route_device
                );
            }
            return false;
        }
        match store.get_terminal_session_unscoped(sid).await {
            Ok(ts) if ts.device_id == device_id => {
                let _ = self.send_to_browser(sid, frame_bytes.to_vec());
                true
            }
            Ok(ts) => {
                tracing::warn!(
                    "dropping {:?} for session={} from device={} (owned by device={})",
                    msg_type,
                    sid,
                    device_id,
                    ts.device_id
                );
                false
            }
            Err(_) => {
                tracing::warn!(
                    "dropping {:?} for unknown session={} from device={}",
                    msg_type,
                    sid,
                    device_id
                );
                false
            }
        }
    }

    /// Relay a bandwidth-throttled download chunk after `delay` — from a
    /// spawned task, never by sleeping on the device read pump. Returns
    /// false when the hub has no self-arc / no captured store (plain-new
    /// test hub); the caller then relays immediately. The caller MUST hold
    /// a queued-bytes reservation (`file_gate.try_reserve_queued`) for the
    /// chunk first — released here once the parked chunk is finally handed
    /// off (gitea#24 S3).
    fn spawn_delayed_relay_to_browser(
        &self,
        device_id: &str,
        msg_type: MsgType,
        sid: &str,
        frame_bytes: &[u8],
        delay: std::time::Duration,
        reservation: crate::file_relay::QueuedFrame,
    ) -> bool {
        let Some(hub) = self.hub_arc() else {
            return false;
        };
        let Some(store) = self.file_gate.store_clone() else {
            return false;
        };
        let device_id = device_id.to_string();
        let sid = sid.to_string();
        let frame = frame_bytes.to_vec();
        tokio::spawn(async move {
            let _reservation = reservation;
            tokio::time::sleep(delay).await;
            hub.relay_to_browser_if_owner(&device_id, msg_type, &sid, &frame, &store)
                .await;
        });
        true
    }

    pub(super) async fn publish_session_activity(
        &self,
        device_id: &str,
        session_id: &str,
        active: bool,
        store: &omts_storage::Store,
    ) -> bool {
        tracing::debug!(
            "activity-trace(omts): publish attempt session={} active={} device={}",
            session_id,
            active,
            device_id
        );
        let session = match store.get_terminal_session_unscoped(session_id).await {
            Ok(session) if session.device_id == device_id => session,
            Ok(session) => {
                tracing::warn!(
                    "dropping activity for session={} from device={} (owned by device={})",
                    session_id,
                    device_id,
                    session.device_id
                );
                return false;
            }
            Err(error) => {
                tracing::warn!(
                    "dropping activity for unknown session={} from device={}: {}",
                    session_id,
                    device_id,
                    error
                );
                return false;
            }
        };
        let effective_active = active && session.status == "running";
        if let Err(error) = store
            .update_terminal_session_activity(session_id, effective_active)
            .await
        {
            tracing::warn!(
                "failed to persist session activity: session={} active={} error={}",
                session_id,
                effective_active,
                error
            );
            return false;
        }
        self.mark_session_activity_published(session_id, effective_active);
        let frame = encode_server_msg(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: session_id.to_string(),
            status: if effective_active {
                "activity_active".to_string()
            } else {
                "activity_idle".to_string()
            },
            ..Default::default()
        });
        if !frame.is_empty() {
            self.broadcast_to_browsers_for_user(&session.user_id, frame);
        }
        true
    }

    /// Tail of a terminal (`exited`/`error`) status: everything the
    /// `TypeStatus` arm does after the DB write — teardown, pending_close
    /// delete, idle publication — plus the relay of the frame itself.
    ///
    /// `session` is the PRE-write DB snapshot. It names the session (same id
    /// the frame's header carries) and drives the two snapshot-derived
    /// decisions: `status == "pending_close"` enables the row delete,
    /// `activity_active` the idle publication.
    ///
    /// Returns false when this transport lost the ownership race while the
    /// handler was parked on the DB write: the frame is then dropped and
    /// everything it was about to do is left to the transport that took over
    /// — the teardown AND the browser notification (omta ends the session on
    /// this very frame and stops reconnecting, so a superseded `exited` must
    /// not end a live one; a real exit is re-reported by the new transport).
    /// The storage UPDATE already checks the device and connection epoch
    /// in the same SQL statement. This check covers the later in-memory
    /// teardown, which does not share that transaction.
    ///
    /// Verdict granularity is deliberate: the epoch re-check and the route
    /// removal are whole-frame verdicts (losing either drops the frame), and
    /// "current" for the relay below means "current at those verdicts" — a
    /// takeover after them still lets the notification through. The P2P clear
    /// is a per-step verdict: a takeover slipping between the two hub write
    /// locks only spares the P2P state and the pending_close row.
    #[allow(clippy::too_many_arguments)]
    async fn finish_terminal_status(
        &self,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
        conn_tx: Option<&mpsc::Sender<OutFrame>>,
        session: &omt_common::models::TerminalSession,
        frame: Vec<u8>,
        store: &omts_storage::Store,
    ) -> bool {
        let session_id = session.id.as_str();
        // Capture the idle-publication debounce verdict BEFORE the route
        // removal: `remove_session_route_if_current` wipes the activity memo,
        // so asking after it would re-create the memo and re-publish an idle
        // transition the sweep may already have delivered. The publication
        // itself still waits for the verdicts below — it used to run before
        // them (codex r3), pushing a superseded frame's `activity_idle` at a
        // session the new transport already owns.
        let publish_idle =
            session.activity_active && self.session_activity_needs_idle_publish(session_id);

        // Re-validate: the DB write can await; a handoff may have completed
        // while this handler was parked on it.
        if !self.transport_epoch_is_current(device_id, client_key, conn_epoch) {
            tracing::warn!(
                "session={} terminal status landed after a transport handoff \
                 ({}:{} epoch {}); route, P2P state, the pending_close row and \
                 the browser notification are left to the new transport",
                session_id,
                device_id,
                client_key,
                conn_epoch
            );
            return false;
        }
        // The route removal's OWN verdict gates the rest, so a handoff
        // landing between the outer check and the removal still loses.
        // Sender-gated where the dispatch carries its own conn_tx (gitea#22:
        // the epoch alone can match a successor after a full
        // disconnect→reconnect cycle re-numbers the DB row).
        if !self.remove_session_route_if_sender_current(
            session_id, device_id, client_key, conn_tx, conn_epoch,
        ) {
            tracing::warn!(
                "session={} teardown raced a transport handoff ({}:{} epoch {}); \
                 route, P2P state, the pending_close row and the browser \
                 notification are left to the new transport",
                session_id,
                device_id,
                client_key,
                conn_epoch
            );
            return false;
        }
        if publish_idle {
            self.publish_session_activity(device_id, session_id, false, store)
                .await;
        }
        self.clear_p2p_and_pending_close_if_sender_current(
            session_id, device_id, client_key, conn_tx, conn_epoch, session, store,
        )
        .await;
        let _ = self.send_to_browser(session_id, frame);
        true
    }

    /// The P2P clear and the pending_close row delete of a terminal teardown.
    /// MUST run after the route removal has won: the clear keeps its own
    /// verdict, because a takeover can land between the two hub write locks —
    /// and when it does, THIS frame must neither wipe the P2P gating state
    /// nor hard-delete the pending_close row the new transport now owns
    /// (that DELETE is conditioned on the id alone; the verdict gate is what
    /// keeps a lost teardown from firing it, the await between the winning
    /// verdict and the DELETE landing is a separate, pre-existing
    /// check-vs-write window).
    /// Returns false when the clear lost the ownership race.
    #[allow(clippy::too_many_arguments)]
    async fn clear_p2p_and_pending_close_if_sender_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_tx: Option<&mpsc::Sender<OutFrame>>,
        conn_epoch: i64,
        session: &omt_common::models::TerminalSession,
        store: &omts_storage::Store,
    ) -> bool {
        if !self.clear_p2p_session_if_sender_current(
            session_id, device_id, client_key, conn_tx, conn_epoch,
        ) {
            tracing::warn!(
                "session={} pending_close teardown raced a transport handoff \
                 ({}:{} epoch {}); P2P state and the pending_close row are \
                 left to the new transport",
                session_id,
                device_id,
                client_key,
                conn_epoch
            );
            return false;
        }
        if session.status == "pending_close" {
            let _ = store.delete_terminal_session_unscoped(session_id).await;
        }
        true
    }

    /// Called by the shared node tick. This is also a compatibility safety net
    /// for older omtc versions that do not emit explicit idle markers.
    pub async fn sweep_session_activity(&self, store: &omts_storage::Store) {
        for session_id in self.take_idle_activity_transitions(Instant::now()) {
            let (device_id, _) = self.get_session_route(&session_id);
            if device_id.is_empty() {
                self.rearm_session_activity_idle_retry(&session_id);
                continue;
            }
            if !self
                .publish_session_activity(&device_id, &session_id, false, store)
                .await
            {
                self.rearm_session_activity_idle_retry(&session_id);
                continue;
            }

            // Fresh output can race the async storage write above. Restore
            // that newer state so the just-written idle transition cannot
            // win after the output observer already saw published=true.
            if self.session_activity_is_active(&session_id) == Some(true) {
                let _ = self
                    .publish_session_activity(&device_id, &session_id, true, store)
                    .await;
            }
        }
        // gitea#34 (codex F3): retry states that were RECEIVED but never
        // published — a transient storage failure at marker dispatch used to
        // lose the transition for good (the sending omtc considers it
        // delivered, and the timeout sweep above skips marker-capable omtc).
        // The memo keeps the verdict unpublished until a publish succeeds.
        for (session_id, active) in self.unpublished_activity_states() {
            let (device_id, _) = self.get_session_route(&session_id);
            if device_id.is_empty() {
                // No route: the memo dies with it (route teardown removes
                // the memo) — nothing to retry here.
                continue;
            }
            if !self
                .publish_session_activity(&device_id, &session_id, active, store)
                .await
            {
                continue;
            }
        }
    }

    /// Legacy/test entry: connection identity is whatever the map CURRENTLY
    /// holds for (device, key). Production traffic arrives through
    /// `handle_client_message_for_conn`, which binds the connection's own
    /// sender captured at registration.
    pub async fn handle_client_message(
        &self,
        device_id: &str,
        client_key: &str,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        let conn_tx = self.client_tx_for(device_id, client_key);
        // Legacy entry: connection identity is whatever the map currently
        // holds (production traffic arrives through `..._for_conn` with the
        // transport's own registration epoch — batch 3b §5.6 closure 4).
        let conn_epoch = self
            .client_conn_epoch(device_id, client_key)
            .unwrap_or(UNBOUND_CONN_EPOCH);
        self.handle_client_message_for_conn(
            device_id,
            client_key,
            conn_epoch,
            conn_tx,
            frame_bytes,
            store,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    /// Route (re-)pin gated on the reporting transport's identity, in the
    /// strongest form available (gitea#22). With the dispatch's own
    /// `conn_tx` the gate is CHANNEL identity — unique per registration,
    /// immune to the epoch re-numbering a full disconnect→reconnect cycle
    /// performs on the DB row. Without it (legacy/test entry points) the
    /// gate degrades to the claimed-epoch comparison, exactly the previous
    /// `repin_session_route_if_current` semantics.
    fn repin_session_route_guarded(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
        conn_tx: Option<&mpsc::Sender<OutFrame>>,
    ) -> bool {
        match conn_tx {
            Some(tx) => {
                self.repin_session_route_if_sender_current(session_id, device_id, client_key, tx)
            }
            None => {
                self.repin_session_route_if_current(session_id, device_id, client_key, conn_epoch)
            }
        }
    }

    pub async fn handle_client_message_for_conn(
        &self,
        device_id: &str,
        client_key: &str,
        // The reporting transport's OWN registration epoch (pumps.rs read
        // pump). Batch 3b §5.6 closure 4: device-leg transport identity on
        // ingress is (device_id, client_key, conn_epoch) — a stale
        // same-key transport must not have its frames attributed to the
        // epoch that replaced it.
        conn_epoch: i64,
        conn_tx: Option<mpsc::Sender<OutFrame>>,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        // Parse only the header for routing decisions; body is opaque.
        let header = match decode_frame(frame_bytes) {
            Ok((h, _body)) => h,
            Err(e) => {
                tracing::warn!(
                    "failed to decode frame header from {}:{}: {}",
                    device_id,
                    client_key,
                    e
                );
                return;
            }
        };

        let msg_type = MsgType::try_from(header.r#type).unwrap_or(MsgType::TypeOutput);

        // issue #16 W2-01: omts 专有的控制帧（handoff / moved / reconnect_hint
        // 等）不该由设备发来。以前 handoff / takeover_complete 有专门分支转发给
        // 浏览器，其余经下面的默认分支原样广播，而 omta 把这些类型当服务端
        // 控制帧、跳过解密直接信任。枚举外的类型号在上面回落成 Output，不在
        // 黑名单里，照旧处理。
        if !super::frame_policy::device_may_send(msg_type) {
            super::frame_policy::note_dropped_frame(
                super::frame_policy::RelayDirection::DeviceToBrowser,
                super::frame_policy::DropReason::FrameType,
                format_args!(
                    "device={}:{} session={} type={}",
                    device_id,
                    client_key,
                    id_head(&header.sid),
                    super::frame_policy::type_label(header.r#type)
                ),
            );
            return;
        }

        match msg_type {
            MsgType::TypeOutput | MsgType::TypeSnapshotBegin | MsgType::TypeSnapshot => {
                // omtc emits empty TypeOutput markers on activity transitions.
                // Reusing the existing data-plane type keeps upgrade skew safe:
                // older peers relay/decrypt an empty payload with no UI effect.
                if msg_type == MsgType::TypeOutput
                    && matches!(header.status.as_str(), "activity_active" | "activity_idle")
                {
                    if header.sid.is_empty() {
                        return;
                    }
                    let requested_active = header.status == "activity_active";
                    let session = match store.get_terminal_session_unscoped(&header.sid).await {
                        Ok(session) if session.device_id == device_id => session,
                        Ok(session) => {
                            tracing::warn!(
                                "dropping activity marker for session={} from device={} (owned by device={})",
                                header.sid,
                                device_id,
                                session.device_id
                            );
                            return;
                        }
                        Err(_) => {
                            // gitea#34 (codex F3): the marker is a fact even
                            // though this lookup failed — record it in the
                            // memo so the node tick retries the publication
                            // instead of silently losing the transition (the
                            // sending omtc will not resend it). The
                            // status=="running" guard is applied by the
                            // retried publish once the DB answers again.
                            self.note_session_activity_marker(&header.sid, requested_active);
                            return;
                        }
                    };
                    let effective_active = requested_active && session.status == "running";
                    if self.note_session_activity_marker(&header.sid, effective_active) {
                        self.publish_session_activity(
                            device_id,
                            &header.sid,
                            effective_active,
                            store,
                        )
                        .await;
                    }
                    return;
                }
                // Forward raw output / snapshot markers to all browsers watching this session.
                tracing::debug!(
                    "client→browser {:?}: session={} from={}:{} status={:?}",
                    msg_type,
                    header.sid,
                    device_id,
                    client_key,
                    header.status
                );
                let owned = self
                    .relay_to_browser_if_owner(device_id, msg_type, &header.sid, frame_bytes, store)
                    .await;
                // Actual PTY output is an active signal even from an older
                // omtc. Snapshot replay carries status=snapshot and must not
                // make an idle shell look busy merely because it was opened.
                // Echo-marked frames are the SIGWINCH redraw a viewer's own
                // resize/refresh just caused (stamped by newer omtc) — the
                // same exclusion applies, otherwise every session a user
                // opens would fabricate a completed-work marker 15s later.
                if owned
                    && msg_type == MsgType::TypeOutput
                    && header.status != "snapshot"
                    && header.status != "echo"
                    && self.note_session_output(&header.sid)
                {
                    self.publish_session_activity(device_id, &header.sid, true, store)
                        .await;
                }
            }
            MsgType::TypeP2pState => {
                // #208: omtc-authored per-viewer path state (the authority —
                // browsers cannot forge it). Ownership-check the session like
                // activity markers, then update the hub state that drives the
                // broadcast filter and the ring-degradation gate. Terminates
                // at omts; never forwarded to browsers.
                if header.sid.is_empty() || header.sender_id == 0 {
                    return;
                }
                // §5.6 (#210): omtc's periodic lease revalidation. The
                // round-trip proves the viewer still has a registered,
                // credential-current browser conn; anything else revokes.
                // Same ownership gate as the active/fallback states below.
                if header.status == "lease_check" {
                    // `conn_tx` IS the asking connection's own sender,
                    // captured at registration and threaded through the
                    // read pump (codex round 6) — the reply can only reach
                    // the transport that asked, no matter what awaits or
                    // reconnects happen below.
                    match store.get_terminal_session_unscoped(&header.sid).await {
                        Ok(ts) if ts.device_id == device_id => {
                            self.handle_p2p_lease_check(
                                &header.sid,
                                header.sender_id,
                                device_id,
                                client_key,
                                conn_epoch,
                                conn_tx,
                                store,
                            )
                            .await;
                        }
                        Ok(_) => {
                            tracing::warn!(
                                "dropping p2p_state lease_check for session={} from device={} (not owner)",
                                header.sid,
                                device_id
                            );
                        }
                        Err(_) => {}
                    }
                    return;
                }
                let active = match header.status.as_str() {
                    "active" => true,
                    "fallback" => false,
                    other => {
                        tracing::warn!(
                            "dropping p2p_state with unknown status '{}' for session={}",
                            other,
                            header.sid
                        );
                        return;
                    }
                };
                match store.get_terminal_session_unscoped(&header.sid).await {
                    Ok(ts) if ts.device_id == device_id => {}
                    Ok(ts) => {
                        tracing::warn!(
                            "dropping p2p_state for session={} from device={} (owned by device={})",
                            header.sid,
                            device_id,
                            ts.device_id
                        );
                        return;
                    }
                    Err(_) => return,
                }
                crate::metrics::observe_p2p_state_frame();
                // The confirming identity is THIS transport's registration
                // epoch — the map's current entry may already belong to the
                // transport that replaced us (§5.6 closure 4).
                self.note_p2p_state(
                    &header.sid,
                    header.sender_id,
                    active,
                    device_id,
                    client_key,
                    conn_epoch,
                );
            }
            MsgType::TypeP2pSignal => {
                // #208: omtc's SIGNAL reply routes point-to-point to the conn
                // that initiated the attempt (header.req_id). Broadcasting it
                // would push an omtc-seq'd frame through WS to a P2P-active
                // viewer and murder its watermark (design record §4) — so this
                // arm does the ownership check itself and NEVER broadcasts.
                if header.sid.is_empty() {
                    return;
                }
                let (route_device, _) = self.get_session_route(&header.sid);
                let owned = if !route_device.is_empty() {
                    route_device == device_id
                } else {
                    matches!(
                        store.get_terminal_session_unscoped(&header.sid).await,
                        Ok(ts) if ts.device_id == device_id
                    )
                };
                if !owned {
                    tracing::warn!(
                        "dropping p2p_signal for session={} from device={} (not owner)",
                        header.sid,
                        device_id
                    );
                    return;
                }
                if !self.route_p2p_signal_reply(&header.sid, &header.req_id, frame_bytes) {
                    tracing::debug!(
                        "dropping p2p_signal reply for session={} attempt={}: unknown/expired attempt",
                        header.sid,
                        header.req_id
                    );
                }
            }
            MsgType::TypeStatus => {
                // Update DB from HEADER fields, then forward.
                tracing::debug!(
                    "client→server status: session={} status={} exit_code={} from={}:{}",
                    header.sid,
                    header.status,
                    header.exit_code,
                    device_id,
                    client_key
                );
                if header.sid.is_empty() {
                    return;
                }
                let session = match store.get_terminal_session_unscoped(&header.sid).await {
                    Ok(ts) if ts.device_id == device_id => ts,
                    Ok(ts) => {
                        tracing::warn!(
                            "dropping status for session={} from device={} (owned by device={})",
                            header.sid,
                            device_id,
                            ts.device_id
                        );
                        return;
                    }
                    Err(_) => {
                        tracing::warn!(
                            "dropping status for unknown session={} from device={}",
                            header.sid,
                            device_id
                        );
                        return;
                    }
                };
                // Epoch guard over the WHOLE state transition (not only the
                // route write below): a replaced transport's late status
                // frame predates the takeover, so none of its writes may
                // land — the DB status update could overwrite a terminal row
                // the NEW transport already reported (stale `running`
                // resurrecting an `exited` session), and the terminal arm's
                // route removal + P2P clear would tear down state the new
                // transport's connect-time rebuild just pinned.
                // `transport_epoch_is_current` is the cheap pre-filter; the
                // route write stays behind `repin_session_route_if_current`
                // because that check and the insert share ONE hub write
                // lock, which a plain pre-check cannot provide.
                if !self.transport_epoch_is_current(device_id, client_key, conn_epoch) {
                    tracing::warn!(
                        "dropping status for session={} from {}:{} — transport epoch {} superseded",
                        header.sid,
                        device_id,
                        client_key,
                        conn_epoch
                    );
                    return;
                }
                // Re-pin the session route to the ARRIVING transport. The REST
                // create pins the route on whichever node served the POST, so
                // with a multi-node pool a session created via the peer node
                // has no route HERE and its P2P grant query defers forever
                // (relay keeps working and hides the loss — the session looks
                // healthy while direct connect is never offered). Status frames
                // arrive on the device's CURRENT transport, making this the
                // same re-pinning the connect-time rebuild (connection.rs)
                // performs, applied continuously. Three guards keep a stale
                // frame from clobbering that: the frame's conn_epoch must
                // still be this transport's registration (a pre-handoff
                // status that entered the handler before the takeover must
                // not overwrite the fresh connect-time route) — checked and
                // written under ONE hub write lock so a concurrent
                // unregister+reconnect cannot slip between check and write —
                // and an already terminal DB row must not get a route
                // resurrected by a late status. Must run BEFORE the
                // exited/error arm below so a terminal status still ends
                // route-less.
                if session.status != "exited" && session.status != "error" {
                    self.repin_session_route_guarded(
                        &header.sid,
                        device_id,
                        client_key,
                        conn_epoch,
                        conn_tx.as_ref(),
                    );
                }
                if !header.status.is_empty() {
                    match store
                        .update_terminal_status_for_connection(
                            &header.sid,
                            device_id,
                            conn_epoch,
                            &header.status,
                            header.exit_code,
                        )
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::debug!(session_id = %header.sid, conn_epoch, "dropping status from superseded connection");
                            return;
                        }
                        Err(e) => {
                            tracing::warn!(session_id = %header.sid, device_id, error = %e, "device status write failed");
                            return;
                        }
                    }
                    if header.status == "exited" || header.status == "error" {
                        // The DB write above can await; a handoff may have
                        // completed while this handler was parked on it.
                        // `finish_terminal_status` re-validates before tearing
                        // anything down, and relays the frame only if this
                        // transport is STILL the current registration at its
                        // verdicts (the epoch re-check and the route removal):
                        // omta ends the session on this frame and stops
                        // reconnecting, so a superseded terminal frame must
                        // not reach the browser (the new transport re-reports
                        // the truth).
                        self.finish_terminal_status(
                            device_id,
                            client_key,
                            conn_epoch,
                            conn_tx.as_ref(),
                            &session,
                            frame_bytes.to_vec(),
                            store,
                        )
                        .await;
                        return;
                    }
                }
                let _ = self.send_to_browser(&header.sid, frame_bytes.to_vec());
            }
            MsgType::TypeClaim => {
                // Spec §6.1 (P0-B): TypeClaim is Class A — body is E2E encrypted
                // and opaque to the server. Routing is driven purely by the
                // plaintext `header.sid`. Multi-session bulk claims use a new
                // TypeReconcile frame (still client→server, Class B).
                tracing::debug!(
                    "client claim: session_id={} from={}:{} (Class A, body opaque)",
                    header.sid,
                    device_id,
                    client_key
                );
                if header.sid.is_empty() {
                    return;
                }
                match store.get_terminal_session_unscoped(&header.sid).await {
                    Ok(ts) if ts.device_id == device_id => {
                        // Sender-gated (gitea#22): the DB lookup `.await`s —
                        // a same-key re-registration in that window must not
                        // end up with a route pointing at the older channel.
                        // The conn_tx a pump dispatch carries is unique to
                        // one registration; without it (legacy/test entry)
                        // fall back to the epoch gate.
                        self.repin_session_route_guarded(
                            &header.sid,
                            device_id,
                            client_key,
                            conn_epoch,
                            conn_tx.as_ref(),
                        );
                    }
                    Ok(ts) => {
                        tracing::warn!(
                            "dropping claim for session={} from device={} (owned by device={})",
                            header.sid,
                            device_id,
                            ts.device_id
                        );
                        return;
                    }
                    Err(_) => {
                        tracing::warn!(
                            "dropping claim for unknown session={} from device={}",
                            header.sid,
                            device_id
                        );
                        return;
                    }
                }
                // Forward the encrypted frame through to the browser(s) of the
                // current holder — they (not us) decrypt, prompt the user, and
                // send TypeClaimAck back. Relay only.
                let _ = self.send_to_browser(&header.sid, frame_bytes.to_vec());
            }
            MsgType::TypeReconcile => {
                tracing::debug!("client reconcile from {}:{}", device_id, client_key);
                // Multi-node epoch guard (#197 §1.2): a replaced transport's
                // reconcile must not touch shared state — its "live" view is
                // stale and would fight the new owner's. Compare this
                // transport's claimed epoch against the registry first.
                if let Some(local_epoch) = self.client_conn_epoch(device_id, client_key) {
                    if local_epoch != 0 {
                        let db_epoch = store
                            .device_epochs(&[device_id.to_string()])
                            .await
                            .ok()
                            .and_then(|m| m.get(device_id).copied());
                        if db_epoch != Some(local_epoch) {
                            tracing::warn!(
                                "dropping reconcile from {}:{} — epoch {} superseded (db {:?})",
                                device_id,
                                client_key,
                                local_epoch,
                                db_epoch
                            );
                            return;
                        }
                    }
                }
                let Ok((_h, body)) = decode_frame(frame_bytes) else {
                    tracing::warn!(
                        "reconcile from {}:{}: failed to decode frame",
                        device_id,
                        client_key
                    );
                    return;
                };
                if body.is_empty() {
                    tracing::warn!(
                        "reconcile from {}:{}: empty body — refusing to act (legacy or malformed)",
                        device_id,
                        client_key
                    );
                    return;
                }
                let Ok(text) = std::str::from_utf8(body) else {
                    tracing::warn!("reconcile from {}:{}: non-utf8 body", device_id, client_key);
                    return;
                };
                let payload: omt_common::reconcile::ReconcilePayload =
                    match serde_json::from_str(text) {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!(
                                "reconcile from {}:{}: legacy or invalid wire format ({}); skipped",
                                device_id,
                                client_key,
                                e
                            );
                            return;
                        }
                    };
                let reported_live = payload.live;
                let reported_exited = payload.recently_exited;
                // The server's own rows for this device, read once. The
                // self-reported ids are filtered against them BEFORE anything
                // downstream looks at them (issue #16 W2-02): one 2 MiB frame
                // carries ~55k ids, and taken at face value they grew the
                // hub's global reconcile memo under its write lock (5 MB per
                // frame, kept for the memo TTL and scanned in full on every
                // reconcile from every device), cost one UPDATE each in
                // recently_exited, and drew a kill frame plus an info line
                // per id. An honest device only reports rows the server knows
                // — bar the hard-delete race the orphan-kill path below
                // exists for — so for honest devices nothing changes.
                //
                // A failed read ends the frame. The raw ids must not go
                // downstream unfiltered, and filtering against nothing
                // would read as "the device reported nothing" — two such
                // frames in a row mark its live sessions lost. omtc tries
                // to send a new snapshot every 60 s; exit records still in
                // the holder's last 100 / 60 minutes are reported again.
                let rows_before = match self.read_reconcile_rows(store, device_id, false).await {
                    Ok(rows) => rows,
                    Err(e) => {
                        tracing::warn!(
                            "reconcile from {}:{}: cannot read the device's sessions ({}); frame skipped, state kept",
                            device_id,
                            client_key,
                            e
                        );
                        return;
                    }
                };
                use std::collections::HashSet;
                let known: HashSet<String> = rows_before.iter().map(|t| t.id.clone()).collect();
                let pending_close_before: HashSet<String> = rows_before
                    .iter()
                    .filter(|t| t.status == "pending_close")
                    .map(|t| t.id.clone())
                    .collect();
                let reported_exited_ids: HashSet<String> =
                    reported_exited.iter().map(|r| r.id.clone()).collect();
                let (live, recently_exited) =
                    filter_reported(&reported_live, reported_exited, &known);
                match store
                    .reconcile_terminal_sessions_for_connection(
                        device_id,
                        &live,
                        &recently_exited,
                        conn_epoch,
                    )
                    .await
                {
                    Ok((reclaimed, tombstoned, offlined)) => {
                        for rec in &recently_exited {
                            if pending_close_before.contains(&rec.id) {
                                // Deliberately NOT epoch-fenced: pending_close
                                // encodes the user's delete intent, which is
                                // owner-independent — whichever connection
                                // observes the exit, the row should converge
                                // to deleted. Takeover PRESERVES sessions, so
                                // the new transport may legitimately report
                                // this same sid live; that's fine because
                                // session ids are server-generated UUIDs
                                // (never reused for a new session), and a
                                // live report for the already-deleted row
                                // lands in the orphan-kill path above. The
                                // fence protects STATUS writes, not this
                                // user-intent teardown.
                                let _ = store.delete_terminal_session_unscoped(&rec.id).await;
                            }
                        }
                        if reclaimed > 0 || tombstoned > 0 || offlined > 0 {
                            tracing::info!(
                                "reconcile device={} live={} recently_exited={} reclaimed={} tombstoned={} offlined={}",
                                device_id,
                                live.len(),
                                recently_exited.len(),
                                reclaimed,
                                tombstoned,
                                offlined
                            );
                            let _ = store
                                .insert_audit(&omt_common::models::AuditEntry {
                                id: 0,
                                user_id: String::new(),
                                device_id: device_id.to_string(),
                                action: "sessions_reconciled".to_string(),
                                source_ip: String::new(),
                                token_prefix: String::new(),
                                details: format!(
                                    "live={} recently_exited={} reclaimed={} tombstoned={} offlined={}",
                                    live.len(), recently_exited.len(),
                                    reclaimed, tombstoned, offlined
                                ),
                                created_at: chrono::Utc::now(),
                            })
                            .await;
                        }

                        // Live reports refresh the reconcile-live memo and are
                        // also the self-heal path for a wrong `lost` marking
                        // (see below). Done before the second read: it only
                        // relies on ids the first read confirmed.
                        self.note_reconcile_live(&live);

                        // Look up the server's view of this device's sessions.
                        // Any id the client reports alive that we don't have a
                        // row for, that is already `exited`, or that carries a
                        // persisted `pending_close` close intent must be killed
                        // so omtc/pty-holder does not leak remote processes.
                        // On a failed read nothing below runs: an empty list
                        // would make every reported id look hard-deleted, and
                        // the kill loop would then take out the live PTYs of
                        // an honest device.
                        let server_rows = match self.read_reconcile_rows(store, device_id, true).await {
                            Ok(rows) => rows,
                            Err(e) => {
                                tracing::warn!(
                                    "reconcile from {}:{}: cannot re-read the device's sessions ({}); orphan kill, route rebuild and lost check skipped this frame",
                                    device_id,
                                    client_key,
                                    e
                                );
                                return;
                            }
                        };
                        use std::collections::HashMap;
                        let server_status: HashMap<String, String> = server_rows
                            .iter()
                            .map(|t| (t.id.clone(), t.status.clone()))
                            .collect();
                        // Skip orphan-kill for sids that omtc also reported in
                        // recently_exited: storage already tombstoned them (or,
                        // for an unknown id, there is nothing to kill), so a
                        // kill frame would be redundant noise.
                        // The kill walks the RAW report — a row hard-deleted
                        // while the device still reports it live must not
                        // leak its PTY — under a per-frame cap, so a frame of
                        // made-up ids costs at most `cap` frames back and one
                        // log line (issue #16 W2-02).
                        let (to_kill, orphans_seen) = plan_orphan_kills(
                            &reported_live,
                            &reported_exited_ids,
                            &server_status,
                        );
                        let mut kills_enqueued = 0usize;
                        for sid in &to_kill {
                            let kill = TerminalMessage {
                                msg_type: "kill".to_string(),
                                session_id: (*sid).to_string(),
                                ..Default::default()
                            };
                            if let Ok(frame) = omt_common::proto::terminal_msg_to_frame(&kill) {
                                // Deliver on the reporting transport's OWN
                                // channel when the dispatch carries it: the
                                // key lookup below can land on a same-key
                                // replacement that registered while this
                                // handler was awaiting the DB (codex P1 #2).
                                let delivered = match conn_tx.as_ref() {
                                    Some(tx) => tx
                                        .try_send(OutFrame::Binary(frame))
                                        .map_err(|e| e.to_string()),
                                    None => self.send_to_client(device_id, client_key, frame),
                                };
                                if delivered.is_ok() {
                                    kills_enqueued += 1;
                                }
                            }
                        }
                        if orphans_seen > 0 {
                            // Ids are the device's own strings and can be as
                            // long as the frame: log a short head of a few.
                            tracing::warn!(
                                device_id,
                                reported = reported_live.len(),
                                known = live.len(),
                                orphans = orphans_seen,
                                planned = to_kill.len(),
                                enqueued = kills_enqueued,
                                examples = ?to_kill
                                    .iter()
                                    .take(4)
                                    .map(|sid| id_head(sid))
                                    .collect::<Vec<_>>(),
                                "reconcile: device reported sessions the server has no live row for"
                            );
                        }

                        // Authoritative route rebuild: any reported live session
                        // that the server still considers alive belongs to this
                        // (device_id, client_key) now. Skip orphans — the kill
                        // frame above will make the client drop them.
                        for sid in &live {
                            if sid.is_empty() {
                                continue;
                            }
                            match server_status.get(sid) {
                                None => continue, // hard-deleted
                                Some(s) if s == "exited" || s == "pending_close" => continue,
                                _ => {}
                            }
                            // A live report for a `lost` row means the lost
                            // marking was wrong (typically a shadow transport's
                            // stale empty reconcile flipped it) — restore it.
                            // Epoch-fenced (issue #11 P0-9): a superseded
                            // connection's restore matches zero rows; the row
                            // is still `lost` under the current owner, so skip
                            // the repin and the running notify too — either
                            // would leak this transport's view past the fence.
                            if server_status.get(sid).map(String::as_str) == Some("lost") {
                                if store
                                    .restore_terminal_session_running_for_connection(
                                        sid, device_id, conn_epoch,
                                    )
                                    .await
                                    .unwrap_or(false)
                                {
                                    tracing::info!(
                                        "reconcile restore: session={} back to running (was wrongly lost)",
                                        sid
                                    );
                                } else {
                                    continue;
                                }
                            }
                            // Sender-gated (gitea#22): this loop runs after
                            // several DB `.await`s — the entry may have been
                            // replaced by a same-key re-registration since
                            // the frame arrived.
                            self.repin_session_route_guarded(
                                sid,
                                device_id,
                                client_key,
                                conn_epoch,
                                conn_tx.as_ref(),
                            );
                            let frame = encode_server_msg(&TerminalMessage {
                                msg_type: "status".to_string(),
                                session_id: sid.clone(),
                                device_id: device_id.to_string(),
                                status: "running".to_string(),
                                ..Default::default()
                            });
                            if !frame.is_empty() {
                                let _ = self.send_to_browser(sid, frame);
                            }
                        }

                        // Reverse reconciliation — the zombie-session fix.
                        // The reconcile payload is the device's authoritative
                        // holder state (transport skips it entirely when the
                        // holder IPC fails). Any server row still `running`
                        // that the device did NOT report — not in live, not in
                        // recently_exited — has a PTY that no longer exists
                        // (holder restarted, device crashed while we slept).
                        // Mark it `lost` — a DISTINCT terminal state: unlike
                        // `exited`, no one ran `exit`; the process vanished.
                        // The grace window keeps freshly-created sessions out
                        // of scope so an early reconcile cannot race TYPE_CREATE,
                        // and each marking needs TWO consecutive reconciles
                        // without a live report (shadow-transport guard).
                        //
                        // The transport also sends this snapshot periodically
                        // (RECONCILE_INTERVAL), so a connection that stays up
                        // converges instead of reconciling only once at
                        // connect time.
                        //
                        // Deliberately NOT `exited`: absence is an inference,
                        // and a wrong `exited` is destructive — the orphan-kill
                        // path treats an `exited` row reported live as a leak
                        // and kills the PTY, while `lost` self-heals via
                        // `restore_terminal_session_running_for_connection`.
                        const LOST_GRACE: chrono::Duration = chrono::Duration::seconds(60);
                        let reported: std::collections::HashSet<&str> = live
                            .iter()
                            .map(String::as_str)
                            .chain(recently_exited.iter().map(|r| r.id.as_str()))
                            .collect();
                        let now = chrono::Utc::now();
                        let mut lost_count = 0usize;
                        for row in &server_rows {
                            if row.status != "running"
                                || reported.contains(row.id.as_str())
                                || now - row.updated_at < LOST_GRACE
                            {
                                continue;
                            }
                            if !self.confirm_lost_candidate(&row.id) {
                                continue; // first miss — candidate only, not confirmed
                            }
                            if store
                                .mark_terminal_session_lost_for_connection(
                                    &row.id, device_id, conn_epoch,
                                )
                                .await
                                .unwrap_or(false)
                            {
                                // Sender-gated teardown (gitea#22): the
                                // mark_lost `.await`ed — a same-key
                                // re-registration in that window may already
                                // have rebuilt this session's route and P2P
                                // state; this loop must not delete them.
                                if self.remove_session_route_if_sender_current(
                                    &row.id,
                                    device_id,
                                    client_key,
                                    conn_tx.as_ref(),
                                    conn_epoch,
                                ) {
                                    self.clear_p2p_session_if_sender_current(
                                        &row.id,
                                        device_id,
                                        client_key,
                                        conn_tx.as_ref(),
                                        conn_epoch,
                                    );
                                } else {
                                    tracing::debug!(
                                        "reconcile lost teardown for session {} stood down: \
                                         registration replaced mid-reconcile",
                                        row.id
                                    );
                                }
                                lost_count += 1;
                                tracing::info!(
                                    "reconcile lost session: device={} session={} (absent from holder snapshot)",
                                    device_id,
                                    row.id
                                );
                                let frame = encode_server_msg(&TerminalMessage {
                                    msg_type: "status".to_string(),
                                    session_id: row.id.clone(),
                                    device_id: device_id.to_string(),
                                    status: "lost".to_string(),
                                    ..Default::default()
                                });
                                if !frame.is_empty() {
                                    let _ = self.send_to_browser(&row.id, frame);
                                }
                            }
                        }
                        if lost_count > 0 {
                            let _ = store
                                .insert_audit(&omt_common::models::AuditEntry {
                                    id: 0,
                                    user_id: String::new(),
                                    device_id: device_id.to_string(),
                                    action: "sessions_lost".to_string(),
                                    source_ip: String::new(),
                                    token_prefix: String::new(),
                                    details: format!(
                                        "lost={} live={} recently_exited={}",
                                        lost_count,
                                        live.len(),
                                        recently_exited.len()
                                    ),
                                    created_at: chrono::Utc::now(),
                                })
                                .await;
                        }
                    }
                    Err(e) => tracing::warn!("reconcile failed: {}", e),
                }
            }
            MsgType::TypeFileOp => {
                // File operation response: forward to browsers.
                self.relay_to_browser_if_owner(
                    device_id,
                    msg_type,
                    &header.sid,
                    frame_bytes,
                    store,
                )
                .await;
            }
            MsgType::TypeAuth | MsgType::TypeSessionKey | MsgType::TypeRekey => {
                // E2E control messages: relay to browser(s).
                self.relay_to_browser_if_owner(
                    device_id,
                    msg_type,
                    &header.sid,
                    frame_bytes,
                    store,
                )
                .await;
            }
            MsgType::TypeClaimPrompt | MsgType::TypeClaimAck => {
                // Spec §6.1: Class A control frames carrying the claim
                // handshake. The server has no key to inspect them — it routes
                // based on header.sid.
                tracing::debug!(
                    "client {:?}: session={} from={}:{}",
                    msg_type,
                    header.sid,
                    device_id,
                    client_key
                );
                self.relay_to_browser_if_owner(
                    device_id,
                    msg_type,
                    &header.sid,
                    frame_bytes,
                    store,
                )
                .await;
            }
            MsgType::TypeHeartbeat => {
                // Class A per-session keepalive; sid is Class B (header) so we
                // can route without decrypting. Ownership gate mirrors
                // relay_to_browser_if_owner, with one addition: when the session
                // is unknown to BOTH the route map and the DB, the client holds
                // a zombie (row hard-deleted while the device was offline,
                // admin purge, state divergence). Silently dropping left the
                // client's heartbeat task running forever and spammed
                // "dropping TypeHeartbeat for unknown session" every 10s.
                // Reply with the same kill frame the reconcile orphan-kill
                // uses so the client tears the session down and self-heals.
                tracing::debug!(
                    "client heartbeat: session={} from={}:{}",
                    header.sid,
                    device_id,
                    client_key
                );
                if header.sid.is_empty() {
                    return;
                }
                let (route_device, _) = self.get_session_route(&header.sid);
                if !route_device.is_empty() {
                    if route_device == device_id {
                        let _ = self.send_to_browser(&header.sid, frame_bytes.to_vec());
                    } else {
                        tracing::warn!(
                            "dropping heartbeat for session={} from device={} (route owned by device={})",
                            header.sid,
                            device_id,
                            route_device
                        );
                    }
                    return;
                }
                match store.get_terminal_session_unscoped(&header.sid).await {
                    Ok(ts) if ts.device_id == device_id => {
                        let _ = self.send_to_browser(&header.sid, frame_bytes.to_vec());
                    }
                    Ok(ts) => {
                        tracing::warn!(
                            "dropping heartbeat for session={} from device={} (owned by device={})",
                            header.sid,
                            device_id,
                            ts.device_id
                        );
                    }
                    Err(_) => {
                        let kill = TerminalMessage {
                            msg_type: "kill".to_string(),
                            session_id: header.sid.clone(),
                            ..Default::default()
                        };
                        if let Ok(frame) = omt_common::proto::terminal_msg_to_frame(&kill) {
                            tracing::info!(
                                "heartbeat for unknown session: sending kill to device={} session={}",
                                device_id,
                                header.sid
                            );
                            let _ = self.send_to_client(device_id, client_key, frame);
                        }
                    }
                }
            }
            MsgType::TypeSignedMetaPut => {
                self.dispatch_signed_meta_put(device_id, client_key, &header, frame_bytes, store)
                    .await;
            }
            MsgType::TypeDeviceRenameAck => {
                // Sprint 2 B4: omtc reply to a POST /user/devices/{id}/rename
                // round-trip. The HTTP handler parked a oneshot waiter keyed
                // by request_id; resolve it here before the default arm tries
                // to relay the ack to a browser (there's no browser session
                // for this frame — it's a server-internal ack).
                use prost::Message;
                let (_h, body) = match decode_frame(frame_bytes) {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::warn!("device_rename_ack: decode frame failed: {}", e);
                        return;
                    }
                };
                let ack = match omt_common::proto::v3::DeviceRenameAckBody::decode(body) {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!("device_rename_ack: decode body failed: {}", e);
                        return;
                    }
                };
                let req_id = ack.request_id;
                if !self.resolve_pending_rename(device_id, client_key, req_id, ack) {
                    tracing::debug!(
                        "device_rename_ack: no pending waiter for request_id={}",
                        req_id
                    );
                }
            }
            MsgType::TypeSessionRenameAck => {
                // omtc reply to POST /api/v1/terminal/sessions/{id}/rename.
                // Same pattern as TypeDeviceRenameAck — resolve the oneshot
                // waiter, don't forward to a browser.
                use prost::Message;
                let (_h, body) = match decode_frame(frame_bytes) {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::warn!("session_rename_ack: decode frame failed: {}", e);
                        return;
                    }
                };
                let ack = match omt_common::proto::v3::SessionRenameAckBody::decode(body) {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!("session_rename_ack: decode body failed: {}", e);
                        return;
                    }
                };
                let req_id = ack.request_id;
                if !self.resolve_pending_session_rename(device_id, client_key, req_id, ack) {
                    tracing::debug!(
                        "session_rename_ack: no pending waiter for request_id={}",
                        req_id
                    );
                }
            }
            MsgType::TypeAuthorizePubkeyAck => {
                use prost::Message;
                let (_h, body) = match decode_frame(frame_bytes) {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::warn!("authorize_pubkey_ack: decode frame failed: {}", e);
                        return;
                    }
                };
                let ack = match omt_common::proto::v3::AuthorizePubkeyAckBody::decode(body) {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!("authorize_pubkey_ack: decode body failed: {}", e);
                        return;
                    }
                };
                let req_id = ack.request_id;
                if !self.resolve_pending_authorize_pubkey(device_id, client_key, req_id, ack) {
                    tracing::debug!(
                        "authorize_pubkey_ack: no pending waiter for request_id={}",
                        req_id
                    );
                }
            }
            MsgType::TypeSignedMetaQuery => {
                self.dispatch_signed_meta_query(device_id, client_key, &header, frame_bytes, store)
                    .await;
            }
            MsgType::TypeSignedMetaDigest => {
                // Relay-only: forward omtc-signed digest to same-user browsers
                // so they can cross-check for silent-delete tamper.
                match store.get_device_by_id_unscoped(device_id).await {
                    Ok(device) => {
                        self.broadcast_to_browsers_for_user(&device.user_id, frame_bytes.to_vec());
                    }
                    Err(_) => {
                        tracing::warn!("signed_meta_digest: unknown device={}", device_id);
                    }
                }
            }
            MsgType::TypeObserverHello
            | MsgType::TypeObserverHelloAck
            | MsgType::TypeObserverAck
            | MsgType::TypeObserverReplayDone => {
                tracing::warn!(
                    "dropping browser↔omts-only observer control {:?} from client {}:{} session={}",
                    msg_type,
                    device_id,
                    client_key,
                    header.sid
                );
            }
            MsgType::TypeP2pAck => {
                // Batch 3b: omtc's uplink watermark ack (acks a viewer's
                // stream) rides the same ownership-gated relay as the
                // default arm; counted by outcome for the §7 ack metrics.
                let relayed = self
                    .relay_to_browser_if_owner(device_id, msg_type, &header.sid, frame_bytes, store)
                    .await;
                crate::metrics::observe_p2p_ack_frame(
                    "uplink",
                    if relayed {
                        "forwarded"
                    } else {
                        "dropped_not_owner"
                    },
                );
            }
            _ => {
                // Per-user file-transfer relay policy (see crate::file_relay):
                // shape/deny the download DATA frames. A deny mid-transfer
                // just drops the chunk — the browser's per-transfer watchdog
                // fails it (download_start is already gated on the
                // browser→device arm, so this only fires on a policy flip
                // mid-transfer).
                if msg_type == MsgType::TypeFileDownloadChunk {
                    // gitea#24 S3 (codex review): verify the sending device
                    // actually owns the session BEFORE any gating cost is
                    // charged to the session owner's budgets — a device that
                    // merely knows a target SID must not be able to consume
                    // that session's token bucket or queued-byte budget.
                    // Route hits are free; a route miss pays the same single
                    // DB lookup the delayed relay would do anyway.
                    let (route_device, _) = self.get_session_route(&header.sid);
                    let owned = if !route_device.is_empty() {
                        route_device == device_id
                    } else {
                        matches!(
                            store.get_terminal_session_unscoped(&header.sid).await,
                            Ok(ts) if ts.device_id == device_id
                        )
                    };
                    if !owned {
                        tracing::warn!(
                            "file download chunk dropped: device={} does not own session={}",
                            device_id,
                            header.sid
                        );
                        return;
                    }
                    // Budget admission comes BEFORE the token bucket (codex
                    // review on gitea#24): a frame refused for budget never
                    // touches the bucket at all, so refused frames cannot
                    // accumulate time-debt that outlives the queue. Every
                    // path below either releases the reservation before
                    // forwarding immediately or hands it to the spawned task.
                    let Some(reservation) = self
                        .file_gate
                        .try_reserve_queued(&header.sid, frame_bytes.len() as u64)
                    else {
                        tracing::info!(
                            "file download chunk REFUSED (queued budget exhausted, bytes or frames): session={}",
                            header.sid
                        );
                        return;
                    };
                    match self
                        .file_gate
                        .check(store, &header.sid, frame_bytes.len() as u64)
                        .await
                    {
                        crate::file_relay::GateVerdict::Denied => {
                            tracing::info!(
                                "file download chunk dropped by relay policy: session={}",
                                header.sid
                            );
                            return;
                        }
                        crate::file_relay::GateVerdict::Throttle(delay) => {
                            if self.spawn_delayed_relay_to_browser(
                                device_id,
                                msg_type,
                                &header.sid,
                                frame_bytes,
                                delay,
                                reservation,
                            ) {
                                return;
                            }
                            // No self-arc (plain-new test hub): relay now.
                        }
                        crate::file_relay::GateVerdict::Allowed => {}
                    }
                }
                // Forward unrecognized client→browser types (for example,
                // future variants and chunked file-transfer responses) through the same
                // device-ownership gate. Closed-by-default avoids ever
                // re-introducing the historic IDOR via a new variant that
                // forgot the explicit check.
                tracing::debug!(
                    "client message type {:?}: forwarding to browser session={} from={}:{}",
                    msg_type,
                    header.sid,
                    device_id,
                    client_key
                );
                self.relay_to_browser_if_owner(
                    device_id,
                    msg_type,
                    &header.sid,
                    frame_bytes,
                    store,
                )
                .await;
            }
        }
    }

    async fn dispatch_signed_meta_put(
        &self,
        device_id: &str,
        client_key: &str,
        header: &omt_common::proto::Header,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        use prost::Message;
        let (_h, body) = match decode_frame(frame_bytes) {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("signed_meta_put: decode frame failed: {}", e);
                return;
            }
        };
        let req = match omt_common::proto::v3::SignedMetaPutBody::decode(body) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("signed_meta_put: decode body failed: {}", e);
                return;
            }
        };
        let user_id = store
            .get_device_by_id_unscoped(device_id)
            .await
            .map(|d| d.user_id)
            .unwrap_or_default();
        let ack = crate::handler_signed_meta::handle_put_for_device(store, device_id, &req).await;

        // Reply ack to sender.
        let ack_body = ack.encode_to_vec();
        let ack_hdr = omt_common::proto::Header {
            sid: header.sid.clone(),
            r#type: MsgType::TypeSignedMetaPutAck as i32,
            ..Default::default()
        };
        if let Ok(ack_frame) = omt_common::proto::encode_frame(&ack_hdr, &ack_body) {
            let _ = self.send_to_client(device_id, client_key, ack_frame);
        }

        // Broadcast stored entries to all browsers.
        if !ack.stored.is_empty() {
            let bcast = omt_common::proto::v3::SignedMetaPutBody {
                entries: ack.stored,
            };
            let bcast_body = bcast.encode_to_vec();
            let bcast_hdr = omt_common::proto::Header {
                r#type: MsgType::TypeSignedMetaPut as i32,
                ..Default::default()
            };
            if let Ok(bcast_frame) = omt_common::proto::encode_frame(&bcast_hdr, &bcast_body) {
                self.broadcast_to_browsers_for_user(&user_id, bcast_frame);
            }
        }
    }

    async fn dispatch_signed_meta_query(
        &self,
        device_id: &str,
        client_key: &str,
        header: &omt_common::proto::Header,
        frame_bytes: &[u8],
        store: &omts_storage::Store,
    ) {
        use prost::Message;
        let (_h, body) = match decode_frame(frame_bytes) {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("signed_meta_query: decode frame failed: {}", e);
                return;
            }
        };
        let req = match omt_common::proto::v3::SignedMetaQueryBody::decode(body) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("signed_meta_query: decode body failed: {}", e);
                return;
            }
        };
        let reply = match store.get_device_by_id_unscoped(device_id).await {
            Ok(device) => {
                crate::handler_signed_meta::handle_query_for_user(store, &device.user_id, &req)
                    .await
            }
            Err(_) => {
                tracing::warn!("signed_meta_query: unknown device={}", device_id);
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
            let _ = self.send_to_client(device_id, client_key, reply_frame);
        }
    }
}

/// Which of a reconcile's reported-live ids the orphan-kill path must
/// address, in report order and at most [`RECONCILE_ORPHAN_KILLS_PER_FRAME`].
/// Returns the kill list and how many distinct orphans the report carried.
///
/// An id is an orphan when the server has no row for it (hard-deleted) or
/// the row is already `exited` / carries a `pending_close` intent. Ids the
/// device also reported in recently_exited are skipped: storage already
/// tombstoned them (or, for an unknown id, there is nothing to kill). Each
/// id is planned at most once per frame, however often it is repeated.
///
/// Whatever is left over is retried on the device's next snapshot. omtc
/// sends one on connect and then every 60 s as best effort, and a kill only
/// lands when the device's queue has room — so a real backlog (the user
/// deleted hundreds of sessions) converges over a few frames, with no hard
/// deadline; a frame of made-up ids costs at most `cap` frames back.
fn plan_orphan_kills<'a>(
    reported_live: &'a [String],
    reported_exited_ids: &std::collections::HashSet<String>,
    server_status: &std::collections::HashMap<String, String>,
) -> (Vec<&'a str>, usize) {
    let cap = RECONCILE_ORPHAN_KILLS_PER_FRAME as usize;
    let mut kills: Vec<&'a str> = Vec::with_capacity(cap.min(reported_live.len()));
    let mut planned: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    let mut orphans = 0usize;
    for sid in reported_live {
        if sid.is_empty() || reported_exited_ids.contains(sid) || planned.contains(sid.as_str()) {
            continue;
        }
        let is_orphan = match server_status.get(sid) {
            None => true, // row was hard-deleted
            Some(s) if s == "exited" || s == "pending_close" => true,
            _ => false,
        };
        if !is_orphan {
            continue;
        }
        planned.insert(sid.as_str());
        orphans += 1;
        if kills.len() < cap {
            kills.push(sid.as_str());
        }
    }
    (kills, orphans)
}

/// What a reconcile report is allowed to reach downstream with: only ids
/// the server has a row for, each of them once (first occurrence wins,
/// report order kept). Unknown ids are the W2-02 problem; repeats of a
/// KNOWN id are the same problem one level down — every copy used to cost
/// an UPDATE or a hub write-lock insert, a route rebuild and a status frame
/// to the browsers, so one id repeated to fill the frame was still a
/// per-frame cost proportional to the frame. For an exit record the first
/// copy's exit code is the one kept.
fn filter_reported(
    reported_live: &[String],
    reported_exited: Vec<omt_common::reconcile::ExitRecord>,
    known: &std::collections::HashSet<String>,
) -> (Vec<String>, Vec<omt_common::reconcile::ExitRecord>) {
    let mut seen_live: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let live: Vec<String> = reported_live
        .iter()
        .filter(|sid| known.contains(*sid) && seen_live.insert(sid.as_str()))
        .cloned()
        .collect();
    let mut seen_exited: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let recently_exited: Vec<omt_common::reconcile::ExitRecord> = reported_exited
        .iter()
        .filter(|rec| known.contains(&rec.id) && seen_exited.insert(rec.id.as_str()))
        .cloned()
        .collect();
    (live, recently_exited)
}

/// How much of a self-reported session id the reconcile warn line shows. A
/// real id is a UUID (36 chars); the raw string can be as long as the frame.
const RECONCILE_LOG_ID_CHARS: usize = 48;

fn id_head(sid: &str) -> &str {
    match sid.char_indices().nth(RECONCILE_LOG_ID_CHARS) {
        Some((cut, _)) => &sid[..cut],
        None => sid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_relay::test_support::*;

    /// Network flaps are not explicit close signals. omts must keep the DB row
    /// as-is and let the browser transport recover.
    #[tokio::test]
    async fn network_flap_keeps_running_until_explicit_close() {
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "devX", "sessX", "running").await;

        // 1) Device disconnect cleanup must not infer session death.
        let (offlined, tombed) = store.mark_device_sessions_offline("devX").await.unwrap();
        assert_eq!((offlined, tombed), (0, 0));
        assert_eq!(
            store
                .get_terminal_session_unscoped("sessX")
                .await
                .unwrap()
                .status,
            "running"
        );

        // 2) Device reconnect with the same session alive is a no-op.
        let live = vec!["sessX".to_string()];
        let (reclaimed, tomb, off) = store
            .reconcile_terminal_sessions("devX", &live, &[])
            .await
            .unwrap();
        assert_eq!((reclaimed, tomb, off), (0, 0, 0));
        assert_eq!(
            store
                .get_terminal_session_unscoped("sessX")
                .await
                .unwrap()
                .status,
            "running",
            "session must stay running across network flaps"
        );
    }

    #[tokio::test]
    async fn force_exit_offline_session_transitions_to_exited() {
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "devY", "sessY", "offline").await;

        assert!(store.force_exit_offline_session("sessY").await.unwrap());
        assert_eq!(
            store
                .get_terminal_session_unscoped("sessY")
                .await
                .unwrap()
                .status,
            "exited"
        );

        // Calling again is a no-op (already exited).
        assert!(!store.force_exit_offline_session("sessY").await.unwrap());
    }

    /// BUG 3 (hard-delete orphan): if the client reports a session id that the
    /// server no longer has a row for, we must tell the client to kill the PTY
    /// instead of silently rebuilding a dead route.
    #[tokio::test]
    async fn reconcile_kills_orphan_hard_deleted_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-live", "offline").await;
        // sess-ghost exists in the client but NOT in the DB (was hard-deleted).

        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-live".into(), "sess-ghost".into()],
            recently_exited: vec![],
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let reconcile = TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: payload_json,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&reconcile).unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        // Drain what the client received. We expect at least one frame:
        // the kill for sess-ghost.
        let mut saw_kill_for_ghost = false;
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    if msg.msg_type == "kill" && msg.session_id == "sess-ghost" {
                        saw_kill_for_ghost = true;
                    }
                    // Must NOT send a kill for the live session.
                    assert!(
                        !(msg.msg_type == "kill" && msg.session_id == "sess-live"),
                        "live session must not be killed"
                    );
                }
            }
        }
        assert!(
            saw_kill_for_ghost,
            "client should receive kill frame for hard-deleted orphan"
        );
    }

    #[tokio::test]
    async fn reconcile_with_massive_unknown_live_ids_stays_bounded() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-live", "offline").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let mut live: Vec<String> = (0..50_000).map(|i| format!("ghost-{i:05}")).collect();
        live.push("sess-live".into());
        let payload = omt_common::reconcile::ReconcilePayload {
            live,
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert_eq!(
            hub.reconcile_live_memo_len(),
            1,
            "the memo must only know the session the server has a row for"
        );
        let mut kills = 0usize;
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    if msg.msg_type == "kill" {
                        kills += 1;
                        assert_ne!(
                            msg.session_id, "sess-live",
                            "a session the server knows must not be killed"
                        );
                    }
                }
            }
        }
        // The cap itself is pinned by `orphan_kill_plan_is_capped…` below:
        // the client channel holds 64 frames and this test drains it only
        // after the frame was handled, so what arrives here is capped by the
        // channel, not by the plan.
        assert!(
            kills >= 1 && kills <= RECONCILE_ORPHAN_KILLS_PER_FRAME as usize,
            "at most the per-frame cap of kill frames, never none: {kills}"
        );
    }

    #[test]
    fn orphan_kill_plan_is_capped_and_keeps_live_sessions() {
        let mut reported = vec![
            String::new(),
            "sess-live".to_string(),
            "sess-dead".to_string(),
            "sess-exited-too".to_string(),
        ];
        reported.extend((0..50_000).map(|i| format!("ghost-{i:05}")));
        let server_status = std::collections::HashMap::from([
            ("sess-live".to_string(), "running".to_string()),
            ("sess-dead".to_string(), "exited".to_string()),
        ]);
        let exited_ids = std::collections::HashSet::from([
            "sess-exited-too".to_string(),
            "ghost-00000".to_string(),
        ]);

        let (kills, orphans) = plan_orphan_kills(&reported, &exited_ids, &server_status);

        assert_eq!(orphans, 50_000, "sess-dead plus the 49,999 ghosts not reported exited");
        let cap = RECONCILE_ORPHAN_KILLS_PER_FRAME as usize;
        assert_eq!(kills.len(), cap, "exactly the per-frame cap, never more");
        assert_eq!(&kills[..2], &["sess-dead", "ghost-00001"], "report order, skipped ids left out");
        assert!(!kills.contains(&"sess-live"));
        assert!(!kills.contains(&"sess-exited-too"));
        assert!(!kills.contains(&"ghost-00000"));
    }

    #[tokio::test]
    async fn reconcile_filters_reported_ids_before_storage() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-run", "running").await;
        let _client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        // ~800 KB of records: well under the 2 MiB frame limit, far over any
        // honest device's real exit list.
        let mut recently_exited: Vec<omt_common::reconcile::ExitRecord> = (0..10_000)
            .map(|i| omt_common::reconcile::ExitRecord {
                id: format!("ghost-{i:05}"),
                exit_code: 0,
                exited_at: chrono::Utc::now(),
            })
            .collect();
        recently_exited.push(omt_common::reconcile::ExitRecord {
            id: "sess-run".to_string(),
            exit_code: 0,
            exited_at: chrono::Utc::now(),
        });
        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited,
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        let rows = store
            .list_terminal_sessions_by_device("dev1")
            .await
            .unwrap_or_default();
        assert_eq!(rows.len(), 1, "no unknown id may create work for a row: {:?}", rows);
        assert_eq!(rows[0].id, "sess-run");
        assert_eq!(rows[0].status, "exited", "the one real exit is still applied");
        let audit = store.list_audit_by_device("dev1", 10).await.unwrap_or_default();
        let line = audit
            .iter()
            .find(|a| a.action == "sessions_reconciled")
            .expect("the real exit is audited");
        assert!(
            line.details.contains("recently_exited=1 ") && line.details.contains("live=0 "),
            "the audit counts what reached storage, not what was reported: {}",
            line.details
        );
    }

    fn exit_rec(id: &str, exit_code: i32) -> omt_common::reconcile::ExitRecord {
        omt_common::reconcile::ExitRecord {
            id: id.to_string(),
            exit_code,
            exited_at: chrono::Utc::now(),
        }
    }

    fn reconcile_frame(
        live: &[&str],
        exited: &[omt_common::reconcile::ExitRecord],
    ) -> Vec<u8> {
        let payload = omt_common::reconcile::ReconcilePayload {
            live: live.iter().map(|s| s.to_string()).collect(),
            recently_exited: exited.to_vec(),
        };
        omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap()
    }

    async fn status_of(store: &omts_storage::Store, sid: &str) -> String {
        store
            .get_terminal_session_unscoped(sid)
            .await
            .unwrap()
            .status
    }

    fn assert_no_kill(client_rx: &mut mpsc::Receiver<OutFrame>, why: &str) {
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                let msg = omt_common::proto::frame_to_terminal_msg(&b).unwrap();
                assert_ne!(msg.msg_type, "kill", "{}: kill for {}", why, msg.session_id);
            }
        }
    }

    #[tokio::test]
    async fn reconcile_kills_nothing_when_the_second_read_fails() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-live", "running").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.fail_reconcile_reads(false, true);

        hub.handle_client_message("dev1", "key1", &reconcile_frame(&["sess-live"], &[]), &store)
            .await;

        assert_no_kill(&mut client_rx, "a failed read");
        assert_eq!(status_of(&store, "sess-live").await, "running");
        assert_eq!(
            hub.reconcile_live_memo_len(),
            1,
            "the live report itself was sound and still refreshes the memo"
        );

        // The next snapshot needs no repair: the session is simply live.
        hub.fail_reconcile_reads(false, false);
        hub.handle_client_message("dev1", "key1", &reconcile_frame(&["sess-live"], &[]), &store)
            .await;
        assert_no_kill(&mut client_rx, "after a failed read");
        assert_eq!(status_of(&store, "sess-live").await, "running");
    }

    #[tokio::test]
    async fn reconcile_keeps_state_when_the_first_read_fails() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-live", "running").await;
        seed_session_on_device(&store, "dev1", "sess-old", "running").await;
        // Old enough for the lost check to apply if the frame were handled
        // as "the device reported nothing".
        for sid in ["sess-live", "sess-old"] {
            store
                .set_terminal_session_updated_at(sid, chrono::Utc::now() - chrono::Duration::seconds(120))
                .await
                .unwrap();
        }
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.fail_reconcile_reads(true, false);

        for _ in 0..2 {
            hub.handle_client_message(
                "dev1",
                "key1",
                &reconcile_frame(&["sess-live"], &[exit_rec("sess-old", 0)]),
                &store,
            )
            .await;
        }

        assert_no_kill(&mut client_rx, "a failed read");
        assert_eq!(status_of(&store, "sess-live").await, "running");
        assert_eq!(
            status_of(&store, "sess-old").await, "running",
            "a skipped frame applies nothing, not even the exit it carried"
        );
        let audit = store.list_audit_by_device("dev1", 10).await.unwrap_or_default();
        assert!(
            audit.iter().all(|a| a.action != "sessions_lost"),
            "a failed read must not cost a live session its status: {:?}",
            audit.iter().map(|a| &a.action).collect::<Vec<_>>()
        );

        // omtc keeps sending snapshots (each carries the exit records
        // still within the holder's last 100 / 60 minutes); the next good
        // read applies it.
        hub.fail_reconcile_reads(false, false);
        hub.handle_client_message(
            "dev1",
            "key1",
            &reconcile_frame(&["sess-live"], &[exit_rec("sess-old", 0)]),
            &store,
        )
        .await;
        assert_no_kill(&mut client_rx, "after a failed read");
        assert_eq!(status_of(&store, "sess-live").await, "running");
        assert_eq!(status_of(&store, "sess-old").await, "exited");
        assert_eq!(hub.reconcile_live_memo_len(), 1);
    }

    #[tokio::test]
    async fn reconcile_repeated_known_ids_reach_downstream_once() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-run", "running").await;
        seed_session_on_device(&store, "dev1", "sess-old", "running").await;
        let _client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        let (_conn, mut browser_rx) = hub.register_browser("sess-run");

        let live = vec!["sess-run"; 2000];
        let exited = vec![exit_rec("sess-old", 0); 2000];
        let frame = reconcile_frame(&live, &exited);
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        let mut status_frames = 0usize;
        while let Ok(b) = browser_rx.try_recv() {
            let msg = omt_common::proto::frame_to_terminal_msg(&b).unwrap();
            assert_eq!(msg.msg_type, "status", "no other frame is expected: {}", msg.msg_type);
            assert_eq!(msg.status, "running");
            status_frames += 1;
        }
        assert_eq!(status_frames, 1, "the browsers hear of a session once per frame");
        let audit = store.list_audit_by_device("dev1", 10).await.unwrap_or_default();
        let line = audit
            .iter()
            .find(|a| a.action == "sessions_reconciled")
            .expect("the real exit is audited");
        assert!(
            line.details.contains("recently_exited=1 ") && line.details.contains("live=1 "),
            "the audit counts sessions, not report entries: {}",
            line.details
        );
        assert_eq!(status_of(&store, "sess-old").await, "exited");
    }

    #[test]
    fn reported_ids_are_filtered_and_deduped_in_report_order() {
        let known = std::collections::HashSet::from(["a".to_string(), "b".to_string()]);
        let live: Vec<String> = ["b", "ghost", "a", "b", "a"].iter().map(|s| s.to_string()).collect();
        let first = exit_rec("b", 3);
        let exited = vec![first.clone(), exit_rec("ghost", 0), exit_rec("b", 7)];

        let (live, exited) = filter_reported(&live, exited, &known);

        assert_eq!(live, ["b", "a"]);
        assert_eq!(exited, [first], "the first record's exit code is the one kept");
    }

    #[test]
    fn orphan_kill_plan_counts_each_id_once() {
        let reported: Vec<String> = ["x", "y", "x", "x"].iter().map(|s| s.to_string()).collect();

        let (kills, orphans) = plan_orphan_kills(&reported, &Default::default(), &Default::default());

        assert_eq!(kills, ["x", "y"]);
        assert_eq!(orphans, 2);
    }

    #[test]
    fn log_id_head_is_bounded() {
        assert_eq!(id_head("short"), "short");
        let long: String = "é".repeat(1000);
        assert_eq!(id_head(&long).chars().count(), RECONCILE_LOG_ID_CHARS);
    }

    /// BUG 3 companion: if the DB row exists but is already `exited`
    /// (soft-tombstone from a prior reconcile), the live PTY on the client
    /// is still an orphan — kill it.
    #[tokio::test]
    async fn reconcile_kills_orphan_exited_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-dead", "exited").await;

        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-dead".into()],
            recently_exited: vec![],
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let reconcile = TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: payload_json,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&reconcile).unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        let mut saw_kill = false;
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    if msg.msg_type == "kill" && msg.session_id == "sess-dead" {
                        saw_kill = true;
                    }
                }
            }
        }
        assert!(
            saw_kill,
            "exited session reported alive by client should be killed"
        );
    }

    #[tokio::test]
    async fn reconcile_resends_kill_for_pending_close_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-close", "running").await;
        store
            .mark_terminal_session_pending_close("u1", "sess-close")
            .await
            .unwrap();

        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-close".into()],
            recently_exited: vec![],
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let reconcile = TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: payload_json,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&reconcile).unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        let mut saw_kill = false;
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    if msg.msg_type == "kill" && msg.session_id == "sess-close" {
                        saw_kill = true;
                    }
                    assert!(
                        !(msg.msg_type == "status" && msg.session_id == "sess-close"),
                        "pending_close session must not be routed as running"
                    );
                }
            }
        }
        assert!(
            saw_kill,
            "pending_close live session should receive retry kill"
        );
    }

    #[tokio::test]
    async fn reconcile_server_list_read_failure_never_kills_live_sessions() {
        let hub = test_hub();
        // One successful list read (the pending_close pre-read), then the
        // post-reconcile read fails.
        let (store, _dir) =
            omts_storage::test_support::test_store_with_list_by_device_fault("dev1", 1).await;
        seed_device_and_session(&store, "dev1", "sess-live", "offline").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-live".into(), "sess-ghost".into()],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        // The pre-read succeeded and the storage reconcile ran: its live
        // reclaim promoted the offline row. This pins that we really hit the
        // POST-read failure path, not the pre-read guard.
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-live")
                .await
                .unwrap()
                .status,
            "running",
            "live reclaim must have run before the post-read failure"
        );
        // With the read failing, the ghost must NOT be classified as an
        // orphan: a successful read would have killed it (see
        // reconcile_kills_orphan_hard_deleted_session).
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    assert_ne!(
                        msg.msg_type, "kill",
                        "a failed session-list read must never produce a kill"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn reconcile_pending_close_read_failure_defers_the_round() {
        let hub = test_hub();
        let (store, _dir) =
            omts_storage::test_support::test_store_with_list_by_device_fault("dev1", 0).await;
        seed_device_and_session(&store, "dev1", "sess-offline", "offline").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-offline".into(), "sess-ghost".into()],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-offline")
                .await
                .unwrap()
                .status,
            "offline",
            "a pre-read failure must skip the round's writes entirely"
        );
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    assert_ne!(msg.msg_type, "kill", "deferred round must not kill");
                }
            }
        }
    }

    #[tokio::test]
    async fn reconcile_read_failure_does_not_mark_lost() {
        let hub = test_hub();
        let (store, _dir) =
            omts_storage::test_support::test_store_with_list_by_device_fault("dev1", 1).await;
        seed_device_and_session(&store, "dev1", "sess-zombie", "running").await;
        store
            .set_terminal_session_updated_at(
                "sess-zombie",
                chrono::Utc::now() - chrono::Duration::seconds(120),
            )
            .await
            .unwrap();
        let _client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();

        // Round 1: pre-read ok, post-read fails. Round 2: pre-read fails.
        // The second miss would have confirmed `lost` if a failed read were
        // treated as an empty snapshot.
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-zombie")
                .await
                .unwrap()
                .status,
            "running",
            "a failed read must not become the second lost confirmation"
        );
    }

    #[tokio::test]
    async fn owned_output_persists_and_pushes_activity_to_user_browsers() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-active", "running").await;
        hub.set_session_route("sess-active", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser_as_user("another-session", "u1");

        let frame = forge_relay_frame(MsgType::TypeOutput, "sess-active", b"work");
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert!(
            store
                .get_terminal_session_unscoped("sess-active")
                .await
                .unwrap()
                .activity_active
        );
        let pushed = browser_rx.try_recv().expect("activity broadcast");
        let msg = omt_common::proto::frame_to_terminal_msg(&pushed).unwrap();
        assert_eq!(msg.session_id, "sess-active");
        assert_eq!(msg.status, "activity_active");
    }

    #[tokio::test]
    async fn forged_and_snapshot_output_do_not_promote_activity() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-idle", "running").await;
        hub.set_session_route("sess-idle", "dev-owner", "key1");

        let forged = forge_relay_frame(MsgType::TypeOutput, "sess-idle", b"forged");
        hub.handle_client_message("dev-attacker", "key1", &forged, &store)
            .await;

        let snapshot_header = omt_common::proto::Header {
            sid: "sess-idle".into(),
            r#type: MsgType::TypeOutput as i32,
            status: "snapshot".into(),
            kv: 1,
            ..Default::default()
        };
        let snapshot = omt_common::proto::encode_frame(&snapshot_header, b"old screen").unwrap();
        hub.handle_client_message("dev-owner", "key1", &snapshot, &store)
            .await;

        assert!(
            !store
                .get_terminal_session_unscoped("sess-idle")
                .await
                .unwrap()
                .activity_active
        );
    }

    #[tokio::test]
    async fn snapshot_v2_frames_forward_verbatim_without_activity_promotion() {
        use omt_common::proto::v3::ObserverResumeResult;
        use omt_common::snapshot_v2::fixed_vectors;

        fn hexv(s: &str) -> Vec<u8> {
            let clean: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            (0..clean.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
                .collect()
        }

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-v2", "running").await;
        hub.set_session_route("sess-v2", "dev-owner", "key1");
        let (conn1, mut browser_rx) = hub.register_browser_as_user("sess-v2", "u1");

        // Establish the observer channel FIRST — without it the ring
        // buffers nothing (browsers.rs `if !has_channels { return; }`) and
        // a V2 transaction lost to a reconnect would be unrecoverable.
        let fresh = observer_hello_frame("sess-v2", "", &[], 0);
        hub.handle_browser_message_for_conn("sess-v2", &conn1, &fresh, &store)
            .await;
        let hello_ack = browser_rx.try_recv().expect("fresh observer hello ack");
        let (_h, fresh_ack_body) = decode_observer_hello_ack(&hello_ack);

        let mut sent = Vec::new();
        for (seq, body_hex) in [
            (101u64, fixed_vectors::BEGIN),
            (102, fixed_vectors::CHUNK0),
            (103, fixed_vectors::CHUNK1),
            (104, fixed_vectors::END),
        ] {
            let header = omt_common::proto::Header {
                sid: "sess-v2".into(),
                r#type: MsgType::TypeSnapshotV2 as i32,
                status: "snapshot".into(),
                kv: 1,
                seq,
                ..Default::default()
            };
            let frame = omt_common::proto::encode_frame(&header, &hexv(body_hex)).unwrap();
            hub.handle_client_message("dev-owner", "key1", &frame, &store)
                .await;
            let pushed = browser_rx.try_recv().expect("V2 frame reaches the browser");
            assert_eq!(&pushed[..], &frame[..], "verbatim forwarding, no re-encode");
            sent.push(frame);
        }

        assert!(
            !store
                .get_terminal_session_unscoped("sess-v2")
                .await
                .unwrap()
                .activity_active
        );
        assert!(hub.session_activity_is_active("sess-v2").is_none());

        // Ring: the buffered frames must replay byte-for-byte on resume.
        hub.unregister_browser("sess-v2", &conn1);
        let (conn2, mut browser_rx2) = hub.register_browser_as_user("sess-v2", "u1");
        let resume = observer_hello_frame(
            "sess-v2",
            &fresh_ack_body.channel_id,
            &fresh_ack_body.resume_token,
            0,
        );
        hub.handle_browser_message_for_conn("sess-v2", &conn2, &resume, &store)
            .await;
        let resume_ack = browser_rx2.try_recv().expect("resume hello ack");
        let (_h, resume_ack_body) = decode_observer_hello_ack(&resume_ack);
        assert_eq!(resume_ack_body.result, ObserverResumeResult::Replay as i32);
        assert_eq!(resume_ack_body.replay_from_seq, 101);
        assert_eq!(resume_ack_body.replay_to_seq, 104);
        for frame in &sent {
            let got = browser_rx2.try_recv().expect("ring replays the V2 frame");
            assert_eq!(&got[..], &frame[..], "ring replay is verbatim");
        }
    }

    /// gitea#8 CT-LEGACY-02 (pre-upgrade path): an omts that does NOT know
    /// enum 57 resolves the unknown type to TypeOutput
    /// (`MsgType::try_from(..).unwrap_or(TypeOutput)`) — exactly how the
    /// currently deployed omts sees a V2 frame. Type 99 stands in for "any
    /// type this build does not know". The relay must forward the frame
    /// verbatim, and the marker status="snapshot" is what keeps the legacy
    /// output-statistics path from promoting activity.
    #[tokio::test]
    async fn unknown_type_falls_back_to_legacy_output_path_verbatim() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-old", "running").await;
        hub.set_session_route("sess-old", "dev-owner", "key1");
        let (_conn, mut browser_rx) = hub.register_browser_as_user("sess-old", "u1");

        // Negative: marked snapshot traffic through the legacy fallback must
        // not count as activity (an idle shell opened by a viewer stays idle).
        let marked = omt_common::proto::Header {
            sid: "sess-old".into(),
            r#type: 99, // unknown to this build → unwrap_or(TypeOutput)
            status: "snapshot".into(),
            kv: 1,
            seq: 7,
            ..Default::default()
        };
        let marked_frame = omt_common::proto::encode_frame(&marked, b"v2-body").unwrap();
        hub.handle_client_message("dev-owner", "key1", &marked_frame, &store)
            .await;
        let pushed = browser_rx
            .try_recv()
            .expect("legacy fallback still forwards the frame");
        assert_eq!(&pushed[..], &marked_frame[..], "verbatim, no re-encode");
        assert!(
            !store
                .get_terminal_session_unscoped("sess-old")
                .await
                .unwrap()
                .activity_active,
            "marked snapshot traffic must not promote activity on the legacy path"
        );
        assert!(hub.session_activity_is_active("sess-old").is_none());

        // Positive control on the SAME path: an unmarked frame counts as
        // output work — which is why the SENDER-side status enforcement
        // (proto::SnapshotStatusRequired) is a load-bearing defense, not
        // decoration: a V2 frame that loses its marker fabricates activity
        // on every pre-upgrade omts.
        let unmarked = omt_common::proto::Header {
            sid: "sess-old".into(),
            r#type: 99,
            status: String::new(),
            kv: 1,
            seq: 8,
            ..Default::default()
        };
        let unmarked_frame = omt_common::proto::encode_frame(&unmarked, b"v2-body").unwrap();
        hub.handle_client_message("dev-owner", "key1", &unmarked_frame, &store)
            .await;
        assert!(
            store
                .get_terminal_session_unscoped("sess-old")
                .await
                .unwrap()
                .activity_active,
            "unmarked frames promote activity on the legacy path (CT-LEGACY-03 omts contrast)"
        );
    }

    /// gitea#8 CT-LEGACY-03 (omts side): a V2 frame that LOST its
    /// status="snapshot" marker still forwards on this (V2-aware) omts and —
    /// unlike the pre-upgrade fallback path — does not touch activity
    /// statistics, because the generic forward arm has no activity logic at
    /// all. Combined with the unknown-type test above, this pins BOTH
    /// generations' behavior for marker-less V2 frames and why the marker is
    /// enforced at the sender, not trusted at the relay.
    #[tokio::test]
    async fn snapshot_v2_without_marker_forwards_but_relies_on_sender_enforcement() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-nomark", "running").await;
        hub.set_session_route("sess-nomark", "dev-owner", "key1");
        let (_conn, mut browser_rx) = hub.register_browser_as_user("sess-nomark", "u1");

        let header = omt_common::proto::Header {
            sid: "sess-nomark".into(),
            r#type: MsgType::TypeSnapshotV2 as i32,
            status: String::new(), // marker lost — sender bug
            kv: 1,
            seq: 9,
            ..Default::default()
        };
        let frame = omt_common::proto::encode_frame(&header, b"v2-body").unwrap();
        hub.handle_client_message("dev-owner", "key1", &frame, &store)
            .await;
        let pushed = browser_rx.try_recv().expect("frame still forwards");
        assert_eq!(&pushed[..], &frame[..]);
        assert!(
            !store
                .get_terminal_session_unscoped("sess-nomark")
                .await
                .unwrap()
                .activity_active,
            "the V2-aware generic arm has no activity statistics"
        );
    }

    #[tokio::test]
    async fn echo_output_does_not_promote_activity() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-echo", "running").await;
        hub.set_session_route("sess-echo", "dev-owner", "key1");
        let (_conn, mut browser_rx) = hub.register_browser_as_user("another-session", "u1");

        // Redraw output a viewer's own attach resize just caused (omtc stamps
        // status="echo") must still reach the browser but never count as work.
        let echo_header = omt_common::proto::Header {
            sid: "sess-echo".into(),
            r#type: MsgType::TypeOutput as i32,
            status: "echo".into(),
            kv: 1,
            ..Default::default()
        };
        let echo = omt_common::proto::encode_frame(&echo_header, b"redraw").unwrap();
        hub.handle_client_message("dev-owner", "key1", &echo, &store)
            .await;

        assert!(
            !store
                .get_terminal_session_unscoped("sess-echo")
                .await
                .unwrap()
                .activity_active
        );
        assert!(hub.session_activity_is_active("sess-echo").is_none());
        while browser_rx.try_recv().is_ok() {}
        // Unmarked output after the echo window still promotes normally.
        let plain = forge_relay_frame(MsgType::TypeOutput, "sess-echo", b"work");
        hub.handle_client_message("dev-owner", "key1", &plain, &store)
            .await;
        assert!(
            store
                .get_terminal_session_unscoped("sess-echo")
                .await
                .unwrap()
                .activity_active
        );
        let pushed = browser_rx.try_recv().expect("activity broadcast");
        let msg = omt_common::proto::frame_to_terminal_msg(&pushed).unwrap();
        assert_eq!(msg.status, "activity_active");
    }

    #[tokio::test]
    async fn activity_sweep_skips_marker_capable_omtc() {
        // Modern omtc owns its idle threshold (client.conf-configurable) and
        // reports transitions itself; the legacy 15s sweep must not clamp it.
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-modern", "sess-modern", "running").await;
        hub.register_client("dev-modern", "key1", "127.0.0.1", "3.48.2", "linux");
        hub.set_session_route("sess-modern", "dev-modern", "key1");
        store
            .update_terminal_session_activity("sess-modern", true)
            .await
            .unwrap();
        hub.inner.write().unwrap().session_activity.insert(
            "sess-modern".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now() - SESSION_ACTIVITY_IDLE_AFTER,
            },
        );

        hub.sweep_session_activity(&store).await;

        assert!(
            store
                .get_terminal_session_unscoped("sess-modern")
                .await
                .unwrap()
                .activity_active
        );
    }

    #[tokio::test]
    async fn activity_sweep_still_covers_legacy_omtc() {
        // Unknown/unparseable client version counts as legacy so the sweep
        // keeps covering builds that cannot report idle transitions.
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-legacy", "sess-legacy", "running").await;
        hub.register_client("dev-legacy", "key1", "127.0.0.1", "3.47.9", "linux");
        hub.set_session_route("sess-legacy", "dev-legacy", "key1");
        store
            .update_terminal_session_activity("sess-legacy", true)
            .await
            .unwrap();
        hub.inner.write().unwrap().session_activity.insert(
            "sess-legacy".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now() - SESSION_ACTIVITY_IDLE_AFTER,
            },
        );

        hub.sweep_session_activity(&store).await;

        assert!(
            !store
                .get_terminal_session_unscoped("sess-legacy")
                .await
                .unwrap()
                .activity_active
        );
    }

    #[tokio::test]
    async fn activity_sweep_persists_and_pushes_idle_transition() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-quiet", "running").await;
        store
            .update_terminal_session_activity("sess-quiet", true)
            .await
            .unwrap();
        hub.set_session_route("sess-quiet", "dev1", "key1");
        hub.inner.write().unwrap().session_activity.insert(
            "sess-quiet".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now() - SESSION_ACTIVITY_IDLE_AFTER,
            },
        );
        let (_conn, mut browser_rx) = hub.register_browser_as_user("another-session", "u1");

        hub.sweep_session_activity(&store).await;

        assert!(
            !store
                .get_terminal_session_unscoped("sess-quiet")
                .await
                .unwrap()
                .activity_active
        );
        let pushed = browser_rx.try_recv().expect("idle broadcast");
        let msg = omt_common::proto::frame_to_terminal_msg(&pushed).unwrap();
        assert_eq!(msg.session_id, "sess-quiet");
        assert_eq!(msg.status, "activity_idle");
    }

    #[tokio::test]
    async fn activity_sweep_retries_when_route_temporarily_missing() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-retry", "running").await;
        store
            .update_terminal_session_activity("sess-retry", true)
            .await
            .unwrap();
        hub.inner.write().unwrap().session_activity.insert(
            "sess-retry".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now() - SESSION_ACTIVITY_IDLE_AFTER,
            },
        );

        hub.sweep_session_activity(&store).await;
        assert!(
            store
                .get_terminal_session_unscoped("sess-retry")
                .await
                .unwrap()
                .activity_active
        );
        assert_eq!(hub.session_activity_is_active("sess-retry"), Some(true));

        hub.set_session_route("sess-retry", "dev1", "key1");
        hub.sweep_session_activity(&store).await;
        assert!(
            !store
                .get_terminal_session_unscoped("sess-retry")
                .await
                .unwrap()
                .activity_active
        );
        assert_eq!(hub.session_activity_is_active("sess-retry"), Some(false));
    }

    #[tokio::test]
    async fn status_exited_deletes_pending_close_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-close", "running").await;
        store
            .mark_terminal_session_pending_close("u1", "sess-close")
            .await
            .unwrap();

        let _rx = hub.register_client("dev1", "key1", "", "", "");
        let epoch = store
            .claim_device_connection("dev1", 1, "", "", "")
            .await
            .unwrap();
        hub.set_client_conn_epoch("dev1", "key1", epoch);
        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-close".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert!(
            store
                .get_terminal_session_unscoped("sess-close")
                .await
                .is_err(),
            "explicit omtc exit should clear the pending_close row"
        );
    }

    #[tokio::test]
    async fn status_from_owning_device_repins_the_session_route() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-repin", "running").await;
        // The wrong-node create class: the session exists and relays fine,
        // but THIS node never learned a route (the REST create pinned it on
        // the peer node), so P2P grant queries defer forever.
        assert_eq!(
            hub.get_session_route("sess-repin"),
            (String::new(), String::new())
        );
        // Production frames arrive through ..._for_conn with the transport's
        // own registration epoch.
        hub.register_client("dev1", "key1", "203.0.113.9:1", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 3);

        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-repin".to_string(),
            status: "running".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        hub.handle_client_message_for_conn("dev1", "key1", 3, None, &frame, &store)
            .await;

        assert_eq!(
            hub.get_session_route("sess-repin"),
            ("dev1".to_string(), "key1".to_string()),
            "owning device's status must re-pin the route to its transport"
        );
    }

    #[tokio::test]
    async fn status_from_stale_transport_epoch_does_not_repin() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-epoch", "running").await;
        // The connect-time rebuild already pinned the NEW transport.
        hub.set_session_route("sess-epoch", "dev1", "key-new");
        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-epoch".to_string(),
            status: "running".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        // A pre-handoff status from the OLD transport — entered the handler
        // before the takeover, unregistered now — must not clobber it.
        hub.handle_client_message_for_conn("dev1", "key-old", 1, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-epoch"),
            ("dev1".to_string(), "key-new".to_string()),
            "a stale epoch must not overwrite the fresh connect-time route"
        );
        // A current-epoch frame from a live transport still repins.
        hub.register_client("dev1", "key-old", "203.0.113.9:2", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key-old", 7);
        hub.handle_client_message_for_conn("dev1", "key-old", 7, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-epoch"),
            ("dev1".to_string(), "key-old".to_string())
        );
    }

    #[tokio::test]
    async fn status_from_same_key_old_epoch_does_not_repin() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-reuse", "running").await;
        hub.register_client("dev1", "key1", "203.0.113.9:4", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-reuse".to_string(),
            status: "running".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        // Same key RE-CLAIMED by a replaced transport (epoch 9): a frame still
        // carrying the pre-replace generation (epoch 4) must not pin a route —
        // its transport identity is gone even though the key still resolves.
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-reuse"),
            (String::new(), String::new()),
            "a same-key stale epoch must not repin the route"
        );
        // The current generation still repins.
        hub.handle_client_message_for_conn("dev1", "key1", 9, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-reuse"),
            ("dev1".to_string(), "key1".to_string())
        );
    }

    #[tokio::test]
    async fn stale_exited_after_new_registration_keeps_new_route() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-handoff", "running").await;
        hub.register_client("dev1", "key1", "203.0.113.9:5", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        claim_through_epoch(&store, "dev1", 9).await;
        // Connect-time rebuild of the NEW transport (epoch 9).
        hub.set_session_route("sess-handoff", "dev1", "key1");

        let exit = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-handoff".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&exit).unwrap();

        // The pre-handoff generation (epoch 4) reports the exit late.
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-handoff"),
            ("dev1".to_string(), "key1".to_string()),
            "a stale epoch's exited must not delete the new transport's route"
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-handoff")
                .await
                .unwrap()
                .status,
            "running",
            "a stale epoch's exited must not write the terminal status"
        );

        // The CURRENT generation's exit still ends the session route-less.
        hub.handle_client_message_for_conn("dev1", "key1", 9, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-handoff"),
            (String::new(), String::new())
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-handoff")
                .await
                .unwrap()
                .status,
            "exited"
        );
    }

    #[tokio::test]
    async fn issue11_status_from_old_node_cannot_write_or_relay_after_peer_claim() {
        let hub = test_hub();
        let (store, db) = mk_store().await;
        seed_device_and_session(&store, "device", "session", "running").await;
        let (_rx, tx, _) = hub.register_client_owned("device", "key", "", "", "", "");
        let old_epoch = store
            .claim_device_connection("device", 1, "", "", "")
            .await
            .unwrap();
        hub.set_client_conn_epoch("device", "key", old_epoch);
        let peer = omts_storage::Store::connect(&db.dsn()).await.unwrap();
        let new_epoch = peer
            .claim_device_connection("device", 2, "", "", "")
            .await
            .unwrap();
        peer.update_terminal_status_for_connection("session", "device", new_epoch, "exited", 0)
            .await
            .unwrap();
        let (_conn, mut browser) = hub.register_browser("session");
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".into(),
            session_id: "session".into(),
            status: "running".into(),
            ..Default::default()
        })
        .unwrap();
        // The local snapshot still claims the old epoch is current. The
        // production entry must consult shared ownership at the write itself.
        assert_eq!(hub.client_conn_epoch("device", "key"), Some(old_epoch));
        hub.handle_client_message_for_conn("device", "key", old_epoch, Some(tx), &frame, &store)
            .await;
        assert_eq!(
            store
                .get_terminal_session_unscoped("session")
                .await
                .unwrap()
                .status,
            "exited"
        );
        assert!(matches!(
            browser.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn issue11_reconcile_writes_are_epoch_fenced_after_peer_claim() {
        let hub = test_hub();
        let (store, db) = mk_store().await;
        seed_device_and_session(&store, "device", "sess-run", "running").await;
        crate::ws_relay::test_support::seed_session_on_device(
            &store,
            "device",
            "sess-lost",
            "lost",
        )
        .await;
        crate::ws_relay::test_support::seed_session_on_device(
            &store, "device", "sess-off", "offline",
        )
        .await;
        let (_rx, tx, _) = hub.register_client_owned("device", "key", "", "", "", "");
        let old_epoch = store
            .claim_device_connection("device", 1, "", "", "")
            .await
            .unwrap();
        hub.set_client_conn_epoch("device", "key", old_epoch);

        // A peer node's claim supersedes the epoch mid-flight. The hub still
        // maps (device,key)→old_epoch while the DB registry now holds
        // new_epoch. The direct storage calls below bypass the handler
        // entirely, so the UPDATE-internal fence is the ONLY guard they
        // exercise; the full handler frame at the end is stopped by the
        // epoch pre-check instead (hub old_epoch vs db new_epoch) — two
        // layers, each asserted by the matching section.
        let peer = omts_storage::Store::connect(&db.dsn()).await.unwrap();
        let new_epoch = peer
            .claim_device_connection("device", 2, "", "", "")
            .await
            .unwrap();
        assert_eq!(hub.client_conn_epoch("device", "key"), Some(old_epoch));

        // Stale-epoch writes are all no-ops across every reconcile shape.
        let exits = vec![omt_common::reconcile::ExitRecord {
            id: "sess-run".into(),
            exit_code: 3,
            exited_at: chrono::Utc::now(),
        }];
        assert_eq!(
            store
                .reconcile_terminal_sessions_for_connection(
                    "device",
                    &["sess-off".into()],
                    &exits,
                    old_epoch
                )
                .await
                .unwrap(),
            (0, 0, 0),
            "a superseded epoch must neither tombstone nor reclaim"
        );
        assert!(!store
            .mark_terminal_session_lost_for_connection("sess-run", "device", old_epoch)
            .await
            .unwrap());
        assert!(!store
            .restore_terminal_session_running_for_connection("sess-lost", "device", old_epoch)
            .await
            .unwrap());
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-run")
                .await
                .unwrap()
                .status,
            "running",
            "the stale exit record must not tombstone the session"
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-lost")
                .await
                .unwrap()
                .status,
            "lost"
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-off")
                .await
                .unwrap()
                .status,
            "offline",
            "the stale live report must not reclaim the session"
        );

        // The same statements under the CURRENT epoch land every shape
        // (fence-off would be equally wrong: live reconciles must work).
        assert_eq!(
            store
                .reconcile_terminal_sessions_for_connection(
                    "device",
                    &["sess-off".into()],
                    &exits,
                    new_epoch
                )
                .await
                .unwrap(),
            (1, 1, 0)
        );
        assert!(store
            .restore_terminal_session_running_for_connection("sess-lost", "device", new_epoch)
            .await
            .unwrap());
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-run")
                .await
                .unwrap()
                .status,
            "exited"
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-off")
                .await
                .unwrap()
                .status,
            "running"
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-lost")
                .await
                .unwrap()
                .status,
            "running"
        );

        // End-to-end sanity on the same interleave: a full reconcile frame
        // from the OLD connection cannot flip what the peer now reports.
        // (sess-off is running under the new owner; the old transport claims
        // it exited.) The handler's epoch pre-check rejects this frame
        // outright (hub holds old_epoch, db holds new_epoch) — this section
        // asserts that first guard layer end-to-end, complementing the
        // direct storage calls above which assert the fence layer.
        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited: vec![omt_common::reconcile::ExitRecord {
                id: "sess-off".into(),
                exit_code: 9,
                exited_at: chrono::Utc::now(),
            }],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".into(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message_for_conn("device", "key", old_epoch, Some(tx), &frame, &store)
            .await;
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-off")
                .await
                .unwrap()
                .status,
            "running",
            "a stale reconcile frame must not tombstone the new owner's running session"
        );

        // Positive control for the lost marking (round-2 review): the
        // stale-epoch call earlier was rejected; under the CURRENT epoch
        // the same call must land on a `running` row.
        assert!(store
            .mark_terminal_session_lost_for_connection("sess-off", "device", new_epoch)
            .await
            .unwrap());
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-off")
                .await
                .unwrap()
                .status,
            "lost"
        );
    }

    #[tokio::test]
    async fn issue11_reconcile_restore_fenced_by_revocation_skips_running_notify() {
        let hub = test_hub();
        let (store, _db) = mk_store().await;
        seed_device_and_session(&store, "device", "sess-lost", "lost").await;
        let (_rx, tx, _) = hub.register_client_owned("device", "key", "", "", "", "");
        let epoch = store
            .claim_device_connection("device", 1, "", "", "")
            .await
            .unwrap();
        hub.set_client_conn_epoch("device", "key", epoch);

        // Revoke WITHOUT touching epochs: the handler's epoch pre-check still
        // passes (hub and registry agree on `epoch`), but every fenced UPDATE
        // requires d.status='active' and now matches zero rows.
        store.admin_revoke_device("device").await.unwrap();
        assert_eq!(hub.client_conn_epoch("device", "key"), Some(epoch));

        let (_conn, mut browser) = hub.register_browser("sess-lost");
        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-lost".into()],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".into(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message_for_conn("device", "key", epoch, Some(tx), &frame, &store)
            .await;
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-lost")
                .await
                .unwrap()
                .status,
            "lost",
            "a revoked device's reconcile must not restore the session"
        );
        assert!(
            matches!(
                browser.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "no `running` status frame may reach the browser when the fence rejects"
        );
    }

    #[tokio::test]
    async fn stale_running_does_not_overwrite_new_terminal_state() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-terminal", "running").await;
        hub.register_client("dev1", "key1", "203.0.113.9:6", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        claim_through_epoch(&store, "dev1", 9).await;
        // The new transport already reported the terminal state.
        store
            .update_terminal_session_status("sess-terminal", "exited", 0)
            .await
            .unwrap();

        let running = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-terminal".to_string(),
            status: "running".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&running).unwrap();
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-terminal")
                .await
                .unwrap()
                .status,
            "exited",
            "a stale epoch's running must not resurrect the terminal row"
        );

        // The current generation may still report liveness for a live row
        // (separate device: the store seeds one row per device id).
        seed_device_and_session(&store, "dev2", "sess-live", "starting").await;
        hub.register_client("dev2", "key2", "203.0.113.9:7", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev2", "key2", 5);
        claim_through_epoch(&store, "dev2", 5).await;
        hub.set_session_route("sess-live", "dev2", "key2");
        let live = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-live".to_string(),
            status: "running".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let live_frame = omt_common::proto::terminal_msg_to_frame(&live).unwrap();
        hub.handle_client_message_for_conn("dev2", "key2", 5, None, &live_frame, &store)
            .await;
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-live")
                .await
                .unwrap()
                .status,
            "running",
            "the current epoch's status write must still land"
        );
    }

    #[tokio::test]
    async fn teardown_after_handoff_keeps_new_transports_route() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-teardown", "running").await;
        // The OLD generation is registered when the status frame is admitted.
        hub.register_client("dev1", "key1", "203.0.113.9:8", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        hub.set_session_route("sess-teardown", "dev1", "key1");

        // ...the frame is parked on the DB write here; meanwhile the NEW
        // generation claims the key and rebuilds its route...
        hub.register_client("dev1", "key1", "203.0.113.9:9", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        hub.set_session_route("sess-teardown", "dev1", "key1");

        // ...and the parked handler resumes its terminal teardown.
        assert!(
            !hub.remove_session_route_if_current("sess-teardown", "dev1", "key1", 4),
            "a superseded teardown must be refused"
        );
        assert!(
            !hub.clear_p2p_session_if_current("sess-teardown", "dev1", "key1", 4),
            "a superseded P2P clear must be refused"
        );
        assert_eq!(
            hub.get_session_route("sess-teardown"),
            ("dev1".to_string(), "key1".to_string()),
            "the new transport's route must survive the stale teardown"
        );

        // The current generation tears its own route down as usual.
        assert!(hub.remove_session_route_if_current("sess-teardown", "dev1", "key1", 9));
        assert_eq!(
            hub.get_session_route("sess-teardown"),
            (String::new(), String::new())
        );
    }

    #[tokio::test]
    async fn stale_terminal_status_after_db_write_is_not_forwarded() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-late", "running").await;
        hub.register_client("dev1", "key1", "203.0.113.9:10", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        hub.set_session_route("sess-late", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess-late");

        // The pre-write snapshot the parked handler carries.
        let snapshot = store
            .get_terminal_session_unscoped("sess-late")
            .await
            .unwrap();
        // The DB write lands; meanwhile the transport is replaced and the new
        // generation rebuilds its route.
        store
            .update_terminal_session_status("sess-late", "exited", 0)
            .await
            .unwrap();
        hub.register_client("dev1", "key1", "203.0.113.9:11", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        hub.set_session_route("sess-late", "dev1", "key1");

        let exit_frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-late".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        })
        .unwrap();

        // The parked handler resumes its terminal tail with the OLD epoch.
        assert!(
            !hub.finish_terminal_status(
                "dev1",
                "key1",
                4,
                None,
                &snapshot,
                exit_frame.clone(),
                &store
            )
            .await,
            "a superseded terminal teardown must be refused"
        );
        assert!(
            browser_rx.try_recv().is_err(),
            "a superseded terminal frame must not end the browser session"
        );
        assert_eq!(
            hub.get_session_route("sess-late"),
            ("dev1".to_string(), "key1".to_string()),
            "the new transport's route must survive the refused teardown"
        );

        // The generation that took over relays its own exit as usual.
        assert!(
            hub.finish_terminal_status("dev1", "key1", 9, None, &snapshot, exit_frame, &store)
                .await
        );
        assert!(
            browser_rx.try_recv().is_ok(),
            "the current generation's terminal frame must still be relayed"
        );
    }

    #[tokio::test]
    async fn stale_terminal_frame_at_entry_is_not_forwarded() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-entry", "running").await;
        hub.register_client("dev1", "key1", "203.0.113.9:12", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        claim_through_epoch(&store, "dev1", 9).await;
        hub.set_session_route("sess-entry", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess-entry");

        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-entry".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        })
        .unwrap();
        // The pre-handoff generation (epoch 4) reports the exit after the
        // takeover: dropped whole, notification included.
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;
        assert!(browser_rx.try_recv().is_err());
        assert_eq!(
            hub.get_session_route("sess-entry"),
            ("dev1".to_string(), "key1".to_string())
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-entry")
                .await
                .unwrap()
                .status,
            "running"
        );

        // The current generation's exit is relayed.
        hub.handle_client_message_for_conn("dev1", "key1", 9, None, &frame, &store)
            .await;
        assert!(
            browser_rx.try_recv().is_ok(),
            "the current generation's exit must reach the browser"
        );
    }

    #[tokio::test]
    async fn superseded_terminal_teardown_spares_pending_close_row_and_p2p_state() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-close", "running").await;
        store
            .mark_terminal_session_pending_close("u1", "sess-close")
            .await
            .unwrap();
        hub.register_client("dev1", "key1", "203.0.113.9:13", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        hub.set_session_route("sess-close", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess-close");
        let (viewer_conn, _viewer_rx) = hub.register_browser("sess-close");
        hub.note_browser_sender_id("sess-close", &viewer_conn, 7);
        hub.note_p2p_state("sess-close", 7, true, "", "", 0);

        let snapshot = store
            .get_terminal_session_unscoped("sess-close")
            .await
            .unwrap();
        assert_eq!(snapshot.status, "pending_close");
        // Takeover completes before the teardown runs.
        hub.register_client("dev1", "key1", "203.0.113.9:14", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        hub.set_session_route("sess-close", "dev1", "key1");

        let exit_frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-close".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        })
        .unwrap();
        assert!(
            !hub.finish_terminal_status(
                "dev1",
                "key1",
                4,
                None,
                &snapshot,
                exit_frame.clone(),
                &store
            )
            .await
        );
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-close")
                .await
                .unwrap()
                .status,
            "pending_close",
            "a superseded teardown must not hard-delete the pending_close row"
        );
        assert!(
            hub.inner.read().unwrap().p2p.contains_key("sess-close"),
            "a superseded teardown must not wipe the P2P state"
        );
        assert!(browser_rx.try_recv().is_err());

        // The generation that owns the session now tears it down for real.
        assert!(
            hub.finish_terminal_status("dev1", "key1", 9, None, &snapshot, exit_frame, &store)
                .await
        );
        assert!(
            store
                .get_terminal_session_unscoped("sess-close")
                .await
                .is_err(),
            "the owning generation's exit must clear the pending_close row"
        );
        assert!(!hub.inner.read().unwrap().p2p.contains_key("sess-close"));
        assert!(browser_rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn pending_close_delete_is_gated_on_the_p2p_clear_verdict() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-gate", "running").await;
        store
            .mark_terminal_session_pending_close("u1", "sess-gate")
            .await
            .unwrap();
        hub.register_client("dev1", "key1", "203.0.113.9:18", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        hub.set_session_route("sess-gate", "dev1", "key1");
        let (viewer_conn, _viewer_rx) = hub.register_browser("sess-gate");
        hub.note_browser_sender_id("sess-gate", &viewer_conn, 7);
        hub.note_p2p_state("sess-gate", 7, true, "", "", 0);

        let snapshot = store
            .get_terminal_session_unscoped("sess-gate")
            .await
            .unwrap();
        // The route removal already won; now the takeover lands.
        assert!(hub.remove_session_route_if_current("sess-gate", "dev1", "key1", 4));
        hub.register_client("dev1", "key1", "203.0.113.9:19", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        hub.set_session_route("sess-gate", "dev1", "key1");
        // Production shape: the stale frame's status UPDATE already landed
        // (id-only WHERE — the deferred residual), so the row no longer says
        // pending_close and the delete intent survives only in the snapshot.
        store
            .update_terminal_session_status("sess-gate", "exited", 0)
            .await
            .unwrap();

        // The clear+delete pair runs with the superseded epoch.
        assert!(
            !hub.clear_p2p_and_pending_close_if_sender_current(
                "sess-gate",
                "dev1",
                "key1",
                None,
                4,
                &snapshot,
                &store
            )
            .await,
            "the P2P clear must lose after the takeover"
        );
        assert!(
            store
                .get_terminal_session_unscoped("sess-gate")
                .await
                .is_ok(),
            "a lost clear verdict must spare the pending_close row from the hard delete"
        );
        assert!(
            hub.inner.read().unwrap().p2p.contains_key("sess-gate"),
            "a lost clear verdict must spare the P2P state"
        );

        // The owning generation clears and deletes.
        assert!(
            hub.clear_p2p_and_pending_close_if_sender_current(
                "sess-gate",
                "dev1",
                "key1",
                None,
                9,
                &snapshot,
                &store
            )
            .await
        );
        assert!(store
            .get_terminal_session_unscoped("sess-gate")
            .await
            .is_err());
        assert!(!hub.inner.read().unwrap().p2p.contains_key("sess-gate"));
    }

    #[tokio::test]
    async fn terminal_idle_publication_waits_for_the_teardown_verdict() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-idle-exit", "running").await;
        store
            .update_terminal_session_activity("sess-idle-exit", true)
            .await
            .unwrap();
        hub.register_client("dev1", "key1", "203.0.113.9:15", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        hub.set_session_route("sess-idle-exit", "dev1", "key1");
        hub.inner.write().unwrap().session_activity.insert(
            "sess-idle-exit".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now(),
            },
        );
        let (_conn, mut user_rx) = hub.register_browser_as_user("another-session", "u1");

        let snapshot = store
            .get_terminal_session_unscoped("sess-idle-exit")
            .await
            .unwrap();
        assert!(snapshot.activity_active);
        // Takeover completes before the teardown runs.
        hub.register_client("dev1", "key1", "203.0.113.9:16", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 9);
        hub.set_session_route("sess-idle-exit", "dev1", "key1");

        let exit_frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-idle-exit".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        })
        .unwrap();
        assert!(
            !hub.finish_terminal_status(
                "dev1",
                "key1",
                4,
                None,
                &snapshot,
                exit_frame.clone(),
                &store
            )
            .await
        );
        assert!(
            user_rx.try_recv().is_err(),
            "a superseded frame must not publish an idle transition"
        );
        assert_eq!(
            hub.session_activity_is_active("sess-idle-exit"),
            Some(true),
            "the refused teardown must not flip the activity memo"
        );

        // The owning generation's exit publishes the idle transition.
        assert!(
            hub.finish_terminal_status("dev1", "key1", 9, None, &snapshot, exit_frame, &store)
                .await
        );
        let pushed = user_rx.try_recv().expect("idle broadcast");
        let msg = omt_common::proto::frame_to_terminal_msg(&pushed).unwrap();
        assert_eq!(msg.status, "activity_idle");
    }

    #[tokio::test]
    async fn terminal_exit_does_not_republish_an_already_delivered_idle() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-debounced", "running").await;
        store
            .update_terminal_session_activity("sess-debounced", true)
            .await
            .unwrap();
        hub.register_client("dev1", "key1", "203.0.113.9:20", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        claim_through_epoch(&store, "dev1", 4).await;
        hub.set_session_route("sess-debounced", "dev1", "key1");
        hub.inner.write().unwrap().session_activity.insert(
            "sess-debounced".into(),
            SessionActivityMemo {
                active: false,
                published: Some(false),
                last_output_at: Instant::now(),
            },
        );
        let (_conn, mut user_rx) = hub.register_browser_as_user("another-session", "u1");
        let (_sconn, mut sess_rx) = hub.register_browser("sess-debounced");

        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-debounced".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;

        assert!(
            user_rx.try_recv().is_err(),
            "an already delivered idle transition must not be republished"
        );
        assert!(
            sess_rx.try_recv().is_ok(),
            "the exit itself must still be relayed"
        );
        assert_eq!(
            hub.get_session_route("sess-debounced"),
            (String::new(), String::new())
        );
    }

    #[tokio::test]
    async fn current_terminal_status_publishes_idle_then_relays_exit() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-win", "running").await;
        store
            .update_terminal_session_activity("sess-win", true)
            .await
            .unwrap();
        hub.register_client("dev1", "key1", "203.0.113.9:17", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        claim_through_epoch(&store, "dev1", 4).await;
        hub.set_session_route("sess-win", "dev1", "key1");
        hub.inner.write().unwrap().session_activity.insert(
            "sess-win".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now(),
            },
        );
        let (_conn, mut user_rx) = hub.register_browser_as_user("another-session", "u1");
        let (_sconn, mut sess_rx) = hub.register_browser("sess-win");

        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-win".to_string(),
            status: "exited".to_string(),
            exit_code: 0,
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;

        let idle =
            omt_common::proto::frame_to_terminal_msg(&user_rx.try_recv().expect("idle")).unwrap();
        assert_eq!(idle.status, "activity_idle");
        let exited =
            omt_common::proto::frame_to_terminal_msg(&sess_rx.try_recv().expect("exit")).unwrap();
        assert_eq!(exited.status, "exited");
        assert_eq!(
            hub.get_session_route("sess-win"),
            (String::new(), String::new())
        );
        assert_eq!(hub.session_activity_is_active("sess-win"), None);
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-win")
                .await
                .unwrap()
                .status,
            "exited"
        );
    }

    #[tokio::test]
    async fn stale_frame_cannot_ride_the_pre_claim_registration_window() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-window", "running").await;
        hub.register_client("dev1", "key1", "203.0.113.9:1", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 4);
        // The re-register happened: epoch reset to 0, claim not yet read back.
        hub.register_client("dev1", "key1", "203.0.113.9:2", "3.56.2", "linux");

        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-window".to_string(),
            status: "error".to_string(),
            exit_code: 1,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        hub.handle_client_message_for_conn("dev1", "key1", 4, None, &frame, &store)
            .await;
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-window")
                .await
                .unwrap()
                .status,
            "running",
            "a stale frame must not write state during the pre-claim window"
        );
        assert_eq!(
            hub.get_session_route("sess-window"),
            (String::new(), String::new()),
            "and it must not have torn the route down either"
        );
    }

    #[tokio::test]
    async fn late_status_for_exited_session_does_not_repin() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-dead", "exited").await;
        hub.register_client("dev1", "key1", "203.0.113.9:3", "3.56.2", "linux");
        hub.set_client_conn_epoch("dev1", "key1", 2);
        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-dead".to_string(),
            status: "running".to_string(),
            exit_code: 0,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        hub.handle_client_message_for_conn("dev1", "key1", 2, None, &frame, &store)
            .await;
        assert_eq!(
            hub.get_session_route("sess-dead"),
            (String::new(), String::new()),
            "a late status must not resurrect a route for a terminal row"
        );
    }

    #[tokio::test]
    async fn status_from_wrong_device_is_ignored() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let status = TerminalMessage {
            msg_type: "status".to_string(),
            session_id: "sess-victim".to_string(),
            status: "exited".to_string(),
            exit_code: 13,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&status).unwrap();
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        let victim = store
            .get_terminal_session_unscoped("sess-victim")
            .await
            .unwrap();
        assert_eq!(victim.status, "running");
        assert!(
            browser_rx.try_recv().is_err(),
            "forged status must not be forwarded to the victim browser"
        );
    }

    #[tokio::test]
    async fn claim_from_wrong_device_is_ignored() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let claim = TerminalMessage {
            msg_type: "claim".to_string(),
            session_id: "sess-victim".to_string(),
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&claim).unwrap();
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        let (route_device, route_key) = hub.get_session_route("sess-victim");
        assert_eq!(route_device, "");
        assert_eq!(route_key, "");
        assert!(
            browser_rx.try_recv().is_err(),
            "forged claim must not be forwarded to the victim browser"
        );
    }

    #[tokio::test]
    async fn output_from_wrong_device_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeOutput,
            "sess-victim",
            b"pwned",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "forged TypeOutput from non-owner device must not reach the victim browser"
        );
    }

    #[tokio::test]
    async fn output_from_owner_device_reaches_browser() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-owner", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-owner");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeOutput,
            "sess-owner",
            b"hello",
        );
        hub.handle_client_message("dev-owner", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_ok(),
            "TypeOutput from owner device must reach browser"
        );
    }

    #[tokio::test]
    async fn snapshot_begin_from_wrong_device_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeSnapshotBegin,
            "sess-victim",
            b"",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "forged TypeSnapshotBegin from non-owner device must not reach the victim browser"
        );
    }

    #[tokio::test]
    async fn file_op_from_wrong_device_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeFileOp,
            "sess-victim",
            b"forged-fileop-body",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "forged TypeFileOp from non-owner device must not reach the victim browser"
        );
    }

    #[tokio::test]
    async fn auth_envelope_from_wrong_device_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        // TypeAuth/TypeSessionKey/TypeRekey share the same relay arm; one is
        // sufficient to lock the gate for the group.
        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeAuth,
            "sess-victim",
            b"forged-auth",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "forged TypeAuth from non-owner device must not reach the victim browser"
        );
    }

    #[tokio::test]
    async fn claim_prompt_from_wrong_device_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        // TypeClaimPrompt/TypeClaimAck share the same relay arm.
        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeClaimPrompt,
            "sess-victim",
            b"forged-claim-prompt",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "forged TypeClaimPrompt from non-owner device must not reach the victim browser"
        );
    }

    #[tokio::test]
    async fn output_via_route_map_fast_path_does_not_hit_storage() {
        // Hot path regression for codex P2a: when a route is already
        // established (the steady state for any active terminal), the gate
        // must answer from the in-memory route map and never touch SQLite.
        // We simulate "SQLite has no row" by leaving the storage device/
        // session unseeded; if the gate consults storage it would observe
        // NotFound and drop the frame.
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        hub.set_session_route("sess-fast", "dev-owner", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess-fast");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeOutput,
            "sess-fast",
            b"fast-path-output",
        );
        hub.handle_client_message("dev-owner", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_ok(),
            "route-map fast path must deliver TypeOutput without consulting storage"
        );
    }

    #[tokio::test]
    async fn output_via_route_map_blocks_wrong_device_without_storage_lookup() {
        // Mirror of above: a non-owner device must be rejected purely from
        // the route-map check, regardless of storage state.
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        hub.set_session_route("sess-fast", "dev-owner", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess-fast");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeOutput,
            "sess-fast",
            b"forged",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "route-map mismatch must drop frames before any storage lookup"
        );
    }

    #[tokio::test]
    async fn unknown_msg_type_is_owner_gated_via_default_arm() {
        // A variant not explicitly handled must still pass through the
        // default arm's ownership gate.
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeFileDownloadStartResp,
            "sess-victim",
            b"forged-file-response",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "default-arm relay must enforce device-ownership; unknown types must not bypass the gate"
        );
    }

    #[tokio::test]
    async fn handoff_from_wrong_device_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        // TypeHandoff/TypeTakeoverComplete share the same relay arm; both
        // carry kv=0 empty bodies per spec §6.1.
        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeHandoff,
            "sess-victim",
            b"",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "forged TypeHandoff from non-owner device must not reach the victim browser"
        );
    }

    #[tokio::test]
    async fn signed_meta_put_from_wrong_device_is_rejected() {
        use omt_common::proto::v3::{
            MsgType, SignedMetaEntry, SignedMetaPutAckBody, SignedMetaPutBody,
        };
        use omt_common::proto::{decode_frame, encode_frame, Header};
        use prost::Message;

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        seed_device_and_session(&store, "dev-attacker", "sess-attacker", "running").await;
        let mut omtc_rx =
            hub.register_client("dev-attacker", "key1", "127.0.0.1", "3.13.1", "linux");
        let (_conn, mut browser_rx) = hub.register_browser_as_user("sess-victim", "u1");

        let body = SignedMetaPutBody {
            entries: vec![SignedMetaEntry {
                scope: "session".into(),
                scope_id: "sess-victim".into(),
                field: "name".into(),
                value: b"pwned".to_vec(),
                rev: 1,
                issued_at: 100,
                signer_fp: "SHA256:x".into(),
                sig: vec![0; 64],
            }],
        };
        let header = Header {
            sid: "sess-attacker".into(),
            r#type: MsgType::TypeSignedMetaPut as i32,
            ..Default::default()
        };
        let frame = encode_frame(&header, &body.encode_to_vec()).unwrap();

        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        let ack_frame = match omtc_rx.try_recv().expect("omtc should receive ack") {
            OutFrame::Binary(frame) => frame,
            other => panic!("unexpected frame: {other:?}"),
        };
        let (ack_header, ack_body) = decode_frame(&ack_frame).unwrap();
        assert_eq!(ack_header.r#type, MsgType::TypeSignedMetaPutAck as i32);
        let ack = SignedMetaPutAckBody::decode(ack_body).unwrap();
        assert_eq!(ack.stored.len(), 0);
        assert_eq!(ack.rejected.len(), 1);
        assert_eq!(ack.rejected[0].reason, "scope_forbidden");
        assert!(store
            .signed_meta_get("session", "sess-victim", "name")
            .await
            .unwrap()
            .is_none());
        assert!(
            browser_rx.try_recv().is_err(),
            "rejected signed-meta write must not broadcast to browsers"
        );
    }

    #[tokio::test]
    async fn omtc_observer_control_frames_are_not_relayed_to_browser() {
        use omt_common::proto::v3::{
            MsgType, ObserverHelloAckBody, ObserverReplayDoneBody, ObserverResumeResult,
        };
        use omt_common::proto::{encode_frame, Header};
        use prost::Message;

        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-a", "running").await;
        hub.register_client("dev-owner", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-a", "dev-owner", "key1");
        let (_conn, mut browser_rx) = hub.register_browser_as_user("sess-a", "u1");

        let ack_frame = encode_frame(
            &Header {
                sid: "sess-a".into(),
                r#type: MsgType::TypeObserverHelloAck as i32,
                ..Default::default()
            },
            &ObserverHelloAckBody {
                active_p2p_preserved: false,
                relay_node_id: 0,
                channel_id: "chan-1".into(),
                resume_token: vec![1, 2, 3, 4],
                connection_epoch: 2,
                result: ObserverResumeResult::Replay as i32,
                replay_from_seq: 7,
                replay_to_seq: 9,
                p2p_decision: "defer".into(),
                p2p_stun_addr: String::new(),
                p2p_policy_flags: 0,
                relay_probe: false,
            }
            .encode_to_vec(),
        )
        .unwrap();
        hub.handle_client_message("dev-owner", "key1", &ack_frame, &store)
            .await;

        let replay_done_frame = encode_frame(
            &Header {
                sid: "sess-a".into(),
                r#type: MsgType::TypeObserverReplayDone as i32,
                ..Default::default()
            },
            &ObserverReplayDoneBody {
                channel_id: "chan-1".into(),
                connection_epoch: 2,
                acked_seq: 9,
            }
            .encode_to_vec(),
        )
        .unwrap();
        hub.handle_client_message("dev-owner", "key1", &replay_done_frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_err(),
            "browser must never receive observer-control frames forged by omtc"
        );
    }

    /// Zombie-session self-heal: a heartbeat for a session unknown to both
    /// the route map and the DB must get a kill frame back (same shape as the
    /// reconcile orphan-kill) instead of being silently dropped — silent drops
    /// left the client heartbeat task running forever and spammed the
    /// "dropping TypeHeartbeat for unknown session" warning every 10s.
    #[tokio::test]
    async fn heartbeat_for_unknown_session_gets_kill() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        // sess-ghost exists on the client but NOT in the DB.
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeHeartbeat,
            "sess-ghost",
            b"hb",
        );
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        let mut saw_kill = false;
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    if msg.msg_type == "kill" && msg.session_id == "sess-ghost" {
                        saw_kill = true;
                    }
                }
            }
        }
        assert!(
            saw_kill,
            "heartbeat for unknown session must trigger a kill frame"
        );
    }

    #[tokio::test]
    async fn heartbeat_for_live_session_is_relayed_not_killed() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-live", "running").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        let (_conn, mut browser_rx) = hub.register_browser("sess-live");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeHeartbeat,
            "sess-live",
            b"hb",
        );
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert!(
            browser_rx.try_recv().is_ok(),
            "heartbeat for a live owned session must be relayed to the browser"
        );
        assert!(
            client_rx.try_recv().is_err(),
            "no kill frame may be sent for a live session"
        );
    }

    #[tokio::test]
    async fn heartbeat_from_wrong_device_is_dropped_without_kill() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-victim", "sess-victim", "running").await;
        let mut attacker_rx =
            hub.register_client("dev-attacker", "key1", "127.0.0.1", "3.13.1", "linux");
        let (_conn, mut browser_rx) = hub.register_browser("sess-victim");

        let frame = forge_relay_frame(
            omt_common::proto::v3::MsgType::TypeHeartbeat,
            "sess-victim",
            b"hb",
        );
        hub.handle_client_message("dev-attacker", "key1", &frame, &store)
            .await;

        assert!(
            attacker_rx.try_recv().is_err(),
            "attacker must not receive any frame (least of all a kill) for a session it does not own"
        );
        assert!(
            browser_rx.try_recv().is_err(),
            "foreign heartbeat must not be relayed to the victim browser"
        );
    }

    /// Zombie-session fix: a `running` row the device did NOT report in its
    /// reconcile (holder restarted / device crashed) must be marked `lost` —
    /// a distinct terminal state from `exited` — and the browser must be told.
    #[tokio::test]
    async fn reconcile_marks_unreported_running_session_lost() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-zombie", "running").await;
        store
            .update_terminal_session_activity("sess-zombie", true)
            .await
            .unwrap();
        // Age the row past the lost-detection grace window.
        store
            .set_terminal_session_updated_at(
                "sess-zombie",
                chrono::Utc::now() - chrono::Duration::seconds(120),
            )
            .await
            .unwrap();
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        let (_conn, mut browser_rx) = hub.register_browser("sess-zombie");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        // Two-phase confirmation: the first empty reconcile only records a
        // candidate — the row must still be running.
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-zombie")
                .await
                .unwrap()
                .status,
            "running",
            "first miss must only record a lost candidate, not mark it"
        );
        // The second consecutive empty reconcile confirms.
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        let lost = store
            .get_terminal_session_unscoped("sess-zombie")
            .await
            .unwrap();
        assert_eq!(
            lost.status, "lost",
            "unreported running session must be marked lost, not exited"
        );
        assert!(
            !lost.activity_active,
            "lost sessions cannot remain output-active"
        );
        let mut saw_lost_status = false;
        while let Ok(b) = browser_rx.try_recv() {
            if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                if msg.msg_type == "status" && msg.status == "lost" {
                    saw_lost_status = true;
                }
            }
        }
        assert!(
            saw_lost_status,
            "browser must receive the lost status frame"
        );
        // The reconcile reply to the client must not contain a kill for a
        // session the client already does not have.
        while let Ok(of) = client_rx.try_recv() {
            if let OutFrame::Binary(b) = of {
                if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                    assert_ne!(msg.msg_type, "kill", "no kill for an already-lost session");
                }
            }
        }
    }

    #[tokio::test]
    async fn shadow_empty_reconcile_cannot_flip_recently_reported_live_sessions() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-alive", "running").await;
        store
            .set_terminal_session_updated_at(
                "sess-alive",
                chrono::Utc::now() - chrono::Duration::seconds(600),
            )
            .await
            .unwrap();

        // Authoritative transport reports it live…
        let live = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-alive".into()],
            recently_exited: vec![],
        };
        let live_frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&live).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message("dev1", "key-real", &live_frame, &store)
            .await;

        // …then the shadow transport's empty reconcile lands seconds later.
        let empty = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited: vec![],
        };
        let empty_frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&empty).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message("dev1", "key-shadow", &empty_frame, &store)
            .await;
        // Even repeated shadow reconciles must not confirm a lost marking
        // while the live memo is fresh.
        hub.handle_client_message("dev1", "key-shadow", &empty_frame, &store)
            .await;

        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-alive")
                .await
                .unwrap()
                .status,
            "running",
            "a live report from the authoritative transport must veto the shadow's empty reconcile"
        );
    }

    /// Self-heal: a wrongly-`lost` session reported live by a later
    /// reconcile flips back to running and the browser is told.
    #[tokio::test]
    async fn live_report_restores_wrongly_lost_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-flipped", "running").await;
        store
            .set_terminal_session_updated_at(
                "sess-flipped",
                chrono::Utc::now() - chrono::Duration::seconds(600),
            )
            .await
            .unwrap();
        // Simulate a wrong lost marking already in the DB.
        store
            .mark_terminal_session_lost("sess-flipped")
            .await
            .unwrap();
        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-flipped")
                .await
                .unwrap()
                .status,
            "lost"
        );
        let (_conn, mut browser_rx) = hub.register_browser("sess-flipped");

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-flipped".into()],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-flipped")
                .await
                .unwrap()
                .status,
            "running",
            "a live report must restore a wrongly-lost session"
        );
        let mut saw_running = false;
        while let Ok(b) = browser_rx.try_recv() {
            if let Ok(msg) = omt_common::proto::frame_to_terminal_msg(&b) {
                if msg.msg_type == "status" && msg.status == "running" {
                    saw_running = true;
                }
            }
        }
        assert!(
            saw_running,
            "browser must be told the session is running again"
        );
    }

    /// Grace window: a freshly-updated `running` row must NOT be marked lost —
    /// an early reconcile (e.g. racing TYPE_CREATE) cannot kill a newborn
    /// session that just hasn't shown up in the holder list yet.
    #[tokio::test]
    async fn reconcile_keeps_fresh_running_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-fresh", "running").await; // updated_at = now

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-fresh")
                .await
                .unwrap()
                .status,
            "running",
            "fresh running session must survive an empty reconcile"
        );
    }

    /// A session the device DOES report live must stay running.
    #[tokio::test]
    async fn reconcile_keeps_live_reported_session_running() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-alive", "running").await;
        store
            .set_terminal_session_updated_at(
                "sess-alive",
                chrono::Utc::now() - chrono::Duration::seconds(600),
            )
            .await
            .unwrap();

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec!["sess-alive".into()],
            recently_exited: vec![],
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: serde_json::to_string(&payload).unwrap(),
            ..Default::default()
        })
        .unwrap();
        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert_eq!(
            store
                .get_terminal_session_unscoped("sess-alive")
                .await
                .unwrap()
                .status,
            "running",
            "a session reported live must never be marked lost"
        );
    }

    #[tokio::test]
    async fn reconcile_recently_exited_deletes_pending_close_session() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-close", "running").await;
        store
            .mark_terminal_session_pending_close("u1", "sess-close")
            .await
            .unwrap();

        let payload = omt_common::reconcile::ReconcilePayload {
            live: vec![],
            recently_exited: vec![omt_common::reconcile::ExitRecord {
                id: "sess-close".to_string(),
                exit_code: 0,
                exited_at: chrono::Utc::now(),
            }],
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let reconcile = TerminalMessage {
            msg_type: "reconcile".to_string(),
            data: payload_json,
            ..Default::default()
        };
        let frame = omt_common::proto::terminal_msg_to_frame(&reconcile).unwrap();

        hub.handle_client_message("dev1", "key1", &frame, &store)
            .await;

        assert!(
            store
                .get_terminal_session_unscoped("sess-close")
                .await
                .is_err(),
            "recently_exited should clear the pending_close row"
        );
    }

    /// Audit smoke test: explicit mutating paths can persist device-scoped
    /// rows. Disconnect cleanup no longer writes sessions_offlined rows.
    #[tokio::test]
    async fn audit_insert_persists_on_device_scope() {
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "devZ", "sessZ", "running").await;

        store
            .insert_audit(&omt_common::models::AuditEntry {
                id: 0,
                user_id: String::new(),
                device_id: "devZ".to_string(),
                action: "sessions_offlined".to_string(),
                source_ip: String::new(),
                token_prefix: String::new(),
                details: "offlined=1 starting_tombed=0".to_string(),
                created_at: chrono::Utc::now(),
            })
            .await
            .expect("insert_audit should succeed");

        let rows = store
            .list_audit_by_device("devZ", 10)
            .await
            .expect("list_audit_by_device");
        assert!(
            rows.iter().any(|r| r.action == "sessions_offlined"),
            "device-scoped audit row should be queryable"
        );
    }
}

#[cfg(test)]
mod reconcile_handler_format_tests {
    #[test]
    fn handler_uses_reconcile_payload_type() {
        // Structural: ws_relay.rs no longer parses the legacy bare-array
        // reconcile body; it parses ReconcilePayload.
        let src = include_str!("client_message.rs");
        assert!(
            src.contains("ReconcilePayload"),
            "ws_relay.rs must reference ReconcilePayload"
        );
        // Build the legacy turbofish needle from pieces so this assertion
        // string itself doesn't trip the contains() check below.
        let legacy_needle = format!("serde_json::from_str::<{}<String>>", "Vec");
        assert!(
            !src.contains(&legacy_needle),
            "ws_relay.rs must NOT parse legacy bare-array reconcile payloads"
        );
    }
}
