//! WebSocket entry points called from the axum route handlers: omtc client
//! connect/takeover and browser terminal attach.

use super::*;

fn initial_browser_status(session_status: &str, omtc_connected: bool) -> Option<&str> {
    if matches!(session_status, "exited" | "error") {
        Some(session_status)
    } else if !omtc_connected {
        Some("offline")
    } else {
        None
    }
}

/// Handle a device client connecting on `/ws/client`.
///
/// `takeover`: if true and another client for this device is already connected,
/// send a handoff message and wait up to 5 s before force-closing. If false,
/// reject the connection with close code 4000.
pub async fn handle_client_ws(
    state: RelayContext,
    ws: WebSocket,
    info: ClientInfo,
    takeover: bool,
) {
    let device_id = info.device_id;
    let client_key = info.client_key;
    let remote_addr = info.remote_addr;
    let client_version = info.client_version;
    let client_os = info.client_os;
    let protocol_version = info.protocol_version;
    let already_connected = state.hub.has_client_connected(&device_id);

    if already_connected {
        if !takeover {
            // Reject: tell the new connection it's already taken.
            let mut ws = ws;
            let close_msg = Message::Close(Some(axum::extract::ws::CloseFrame {
                code: CLOSE_ALREADY_CONNECTED,
                reason: "already connected".into(),
            }));
            let _ = ws.send(close_msg).await;
            return;
        }

        // Takeover: signal existing clients to hand off, then wait.
        tracing::info!(
            "client takeover requested for device {}, sending handoff",
            device_id
        );
        let takeover_start = std::time::Instant::now();
        {
            let inner = state.hub.inner.read().unwrap();
            if let Some(device_map) = inner.clients.get(&device_id) {
                tracing::debug!(
                    "takeover: {} existing client(s) for device {}",
                    device_map.len(),
                    device_id
                );
                let handoff_frame = encode_server_msg(&TerminalMessage {
                    msg_type: "handoff".to_string(),
                    device_id: device_id.clone(),
                    ..Default::default()
                });
                for (key, entry) in device_map.iter() {
                    tracing::debug!("takeover: sending handoff to client_key={}", key);
                    if !handoff_frame.is_empty() {
                        let _ = entry.tx.try_send(OutFrame::Binary(handoff_frame.clone()));
                    }
                }
            }
        }

        // Wait up to 5 s for old connections to vacate.
        let mut waited = Duration::ZERO;
        let step = Duration::from_millis(100);
        while waited < Duration::from_secs(5) {
            tokio::time::sleep(step).await;
            waited += step;
            if !state.hub.has_client_connected(&device_id) {
                tracing::debug!("takeover: old client(s) disconnected after {:?}", waited);
                break;
            }
        }

        // Force-remove any stragglers.
        if state.hub.has_client_connected(&device_id) {
            tracing::warn!(
                "force-closing old clients for device {} after takeover timeout ({:?}) with close code {}",
                device_id,
                waited,
                CLOSE_TAKEOVER_EVICTED
            );
            state.hub.disconnect_client_with_close(
                &device_id,
                CLOSE_TAKEOVER_EVICTED,
                "takeover_evicted",
            );
        }
        tracing::debug!(
            "takeover: handoff phase took {:?}",
            takeover_start.elapsed()
        );
    }

    // #28 pre-register owner re-check: the handshake verified the owner
    // once, but a disable/deletion can land on another node between the
    // HTTP check and this registration. Mirrors the browser path's
    // post-register auth check — fail closed (drop this connection's
    // epoch immediately) instead of waiting a full node tick. This is an
    // ADMISSION point, so lookup failures (NotFound from a deletion
    // cascade, DB blips) also refuse: a turned-away connection simply
    // reconnects, while EXISTING connections stay up under the tick's
    // fail-open rule.
    let owner_verifiably_active = match state.store.get_device_by_id_unscoped(&device_id).await {
        Ok(device) => match state.store.get_user_access(&device.user_id).await {
            Ok(owner) => owner.status == "active",
            Err(e) => {
                tracing::warn!("omtc register: owner lookup failed for {}: {e}", device_id);
                false
            }
        },
        Err(e) => {
            tracing::warn!("omtc register: device lookup failed for {}: {e}", device_id);
            false
        }
    };
    if !owner_verifiably_active {
        tracing::info!(
            "omtc register refused: owner of {} is not verifiably active",
            device_id
        );
        state.hub.disconnect_client(&device_id);
        return;
    }

    // Register the new client.
    let (rx, conn_tx, same_process) = state.hub.register_client_owned(
        &device_id,
        &client_key,
        &remote_addr,
        &client_version,
        &client_os,
        &protocol_version,
    );
    tracing::info!(
        "omtc connected: {}:{} from {} (v{}, os={}, protocol={}, same_process={})",
        device_id,
        client_key,
        remote_addr,
        client_version,
        client_os,
        protocol_version,
        same_process
    );

    // Multi-node (#197 §1.2): claim device ownership in the shared registry.
    // ODKU bumps conn_epoch — the read-back epoch identifies THIS transport
    // for every epoch guard (refresh / release / reconcile / heartbeat
    // self-check). Without a claim we cannot serve the device: refuse.
    let conn_epoch = match state
        .store
        .claim_device_connection(
            &device_id,
            state.node_id,
            &remote_addr,
            &client_version,
            &client_os,
        )
        .await
    {
        Ok(epoch) => epoch,
        Err(e) => {
            tracing::error!("claim failed for device {device_id}: {e} — dropping connection");
            // Sender-gated (gitea#22): the claim `.await`ed, so a same-key
            // re-registration may already hold this map slot — only remove
            // the entry when it is still THIS registration's channel.
            state
                .hub
                .unregister_client_if_sender_current(&device_id, &client_key, Some(&conn_tx));
            return;
        }
    };
    // Same gate: a same-key replacement during the claim `.await` must not
    // have its fresh epoch stamped over by this (older) registration.
    if !state.hub.set_client_conn_epoch_if_sender_current(
        &device_id,
        &client_key,
        &conn_tx,
        conn_epoch,
    ) {
        tracing::warn!(
            "claim {}:{} returned epoch {} but the registration was replaced mid-claim — stale connection stands down",
            device_id,
            client_key,
            conn_epoch
        );
        return;
    }

    // Update device version in DB
    if !client_version.is_empty() || !client_os.is_empty() {
        let _ = state
            .store
            .update_device_client_metadata(&device_id, &client_version, &client_os)
            .await;
    }

    // Fire connect callback so device/session status can be refreshed.
    // The callback is idempotent.
    state.hub.fire_connect(&device_id);

    // Rebuild session routes from DB for active sessions on this device.
    // After a server restart the in-memory route table is empty, so we need
    // to restore routes before notifying browsers.
    if let Ok(sessions) = state
        .store
        .list_terminal_sessions_by_device(&device_id)
        .await
    {
        let active: Vec<&str> = sessions
            .iter()
            .filter(|ts| matches!(ts.status.as_str(), "running" | "starting" | "offline"))
            .map(|ts| ts.id.as_str())
            .collect();
        tracing::debug!(
            "rebuilding routes for {} reclaimable sessions: {:?}",
            active.len(),
            active
        );
        for ts in &sessions {
            if matches!(ts.status.as_str(), "running" | "starting" | "offline") {
                // Seed the memo with the DURABLE truth, never force an idle
                // here — not even for a fresh omtc process. The reconnecting
                // omtc replays its own activity state right after the claim
                // (cmd_terminal.rs: on_connect lists holder sessions and
                // re-sends markers; a fresh process has no tracker entries
                // and therefore replays idle, which is what clears a ghost).
                // Forcing an idle at connect time misreported every working
                // session as done after each omts restart/deploy: the server
                // forgets last_device_pid, so the SAME omtc process
                // reconnects as same_process=false while its sessions are
                // still working, and recovery then waited for the next
                // non-echo PTY output — minutes for a claude session sitting
                // on a long API call (2026-09-17 working-status report).
                //
                // Sender-gated (gitea#22): the list query `.await`s — a
                // same-key re-registration in that window must not have its
                // routes overwritten (nor its fresh activity replay re-seeded
                // with this transport's durable view) by the older loop.
                if !state.hub.rebuild_session_route_if_sender_current(
                    &ts.id,
                    &device_id,
                    &client_key,
                    &conn_tx,
                    ts.activity_active,
                ) {
                    tracing::debug!(
                        "route rebuild for session {} stood down: registration replaced mid-reclaim",
                        ts.id
                    );
                }
            }
        }
    }

    // Notify browsers that the device has reconnected (if applicable).
    state
        .hub
        .notify_browsers_device_reconnected(&device_id, same_process);

    let (sink, stream) = ws.split();

    let state_read = state.clone();
    let device_id_read = device_id.clone();
    let client_key_read = client_key.clone();

    tokio::spawn(client_write_pump(sink, rx));

    // Tell the client the takeover is complete so it can start forwarding
    // holder output.  Before this message, the client gates output to avoid
    // doubling (both old and new transports reading from the same PTY holder).
    if takeover {
        tracing::debug!(
            "takeover: sending takeover_complete to {}:{}",
            device_id,
            client_key
        );
        let frame = encode_server_msg(&TerminalMessage {
            msg_type: "takeover_complete".to_string(),
            ..Default::default()
        });
        if !frame.is_empty() {
            let _ = state.hub.send_to_client(&device_id, &client_key, frame);
        }
    }

    tokio::spawn(client_read_pump(
        stream,
        state_read,
        device_id_read,
        client_key_read,
        conn_epoch,
        conn_tx.downgrade(),
    ));
}

/// Handle a browser connecting on `/ws/terminal/{session_id}`.
pub async fn handle_browser_ws(
    state: RelayContext,
    ws: WebSocket,
    session_id: String,
    user_id: String,
    expected_role: String,
    expected_auth_version: u64,
) {
    // Look up the terminal session.
    let ts = match state.store.get_terminal_session_unscoped(&session_id).await {
        Ok(ts) => ts,
        Err(_) => {
            let mut ws = ws;
            if let Ok(frame) = terminal_msg_to_frame(&TerminalMessage {
                msg_type: "error".to_string(),
                session_id: session_id.clone(),
                status: "session_not_found".to_string(),
                ..Default::default()
            }) {
                let _ = ws.send(Message::Binary(frame.into())).await;
            }
            return;
        }
    };

    // Stale routes fall through to the offline path and client-side re-query.
    if let Some(node_id) = other_online_node(&state.store, state.node_id, &ts.device_id).await {
        tracing::info!(
            "browser attach for session {} on wrong node {} (owner {}): moved",
            session_id,
            state.node_id,
            node_id
        );
        let mut ws = ws;
        if let Ok(frame) = terminal_msg_to_frame(&TerminalMessage {
            msg_type: "moved".to_string(),
            session_id: session_id.clone(),
            node_id: node_id as i32,
            ..Default::default()
        }) {
            let _ = ws.send(Message::Binary(frame.into())).await;
        }
        let _ = ws
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: CLOSE_MOVED,
                reason: "moved".into(),
            })))
            .await;
        return;
    }

    let (sink, stream) = ws.split();
    // B3: bind this browser WS to its authenticated user_id so logout
    // can find it and close the channel. The auth snapshot (role +
    // auth_version) rides along so the heartbeat tick can re-check it
    // against the DB (multi-node P0-2: revocation on any node must close
    // browsers on every node).
    let (conn_id, rx) = state.hub.register_browser_verified(
        &session_id,
        &user_id,
        &expected_role,
        expected_auth_version,
    );

    // Close the gap between the HTTP-side JWT check and this hub registration.
    // If revocation happened before registration, this post-register check
    // removes the late arrival. If it happens afterwards, the revocation sweep
    // sees the registered entry and removes it.
    let auth_is_current = browser_auth_is_current(
        &state.store,
        &user_id,
        &expected_role,
        expected_auth_version,
    )
    .await;
    if !auth_is_current {
        state.hub.unregister_browser(&session_id, &conn_id);
        tracing::info!(
            user_id = %user_id,
            session_id = %session_id,
            "browser websocket rejected after post-upgrade auth recheck"
        );
        return;
    }

    tracing::info!("browser connected: session={} conn={}", session_id, conn_id);

    // Spawn write and read pumps.
    let state_read = state.clone();
    let session_id_read = session_id.clone();
    let conn_id_read = conn_id.clone();

    tokio::spawn(write_pump(sink, rx));
    tokio::spawn(browser_read_pump(
        stream,
        state_read,
        session_id_read,
        conn_id_read,
    ));

    // Send stored files_cwd to THIS browser only (not broadcast).
    {
        let inner = state.hub.inner.read().unwrap();
        if let Some(cwd) = inner.files_cwd.get(&session_id) {
            let frame = encode_server_msg(&TerminalMessage {
                msg_type: "files_cwd".to_string(),
                session_id: session_id.clone(),
                cwd: cwd.clone(),
                ..Default::default()
            });
            if !frame.is_empty() {
                let _ = state.hub.send_to_browser_conn(&session_id, &conn_id, frame);
            }
        }
    }

    // Send initial status based on session state — to THIS browser only.
    // A missing omtc transport is recoverable: keep the terminal entry alive
    // so the browser's always-on reconnect path can attach after omtc returns.
    if let Some(status) =
        initial_browser_status(&ts.status, state.hub.is_client_connected(&ts.device_id))
    {
        let frame = encode_server_msg(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: session_id.clone(),
            status: status.to_string(),
            exit_code: ts.exit_code,
            ..Default::default()
        });
        if !frame.is_empty() {
            let _ = state.hub.send_to_browser_conn(&session_id, &conn_id, frame);
        }
    }

    // Past the offline gate, browser attach no longer triggers any
    // server-synthesized plaintext refresh/snapshot traffic here. The browser's
    // post-auth encrypted refresh is the authoritative attach snapshot request.
}

async fn browser_auth_is_current(
    store: &omts_storage::Store,
    user_id: &str,
    expected_role: &str,
    expected_auth_version: u64,
) -> bool {
    store
        .get_user_access(user_id)
        .await
        .is_ok_and(|user| user.matches_session(expected_role, expected_auth_version))
}

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn post_register_auth_check_rejects_a_revoked_version() {
        let server = crate::test_utils::test_server().await;
        assert!(browser_auth_is_current(&server.state.store, "test-admin", "admin", 0,).await);

        server
            .state
            .store
            .update_user_password("test-admin", "replacement-hash")
            .await
            .expect("bump auth version");

        assert!(!browser_auth_is_current(&server.state.store, "test-admin", "admin", 0,).await);
    }

    #[test]
    fn browser_ws_connect_no_longer_sends_legacy_plaintext_refresh_or_snapshot_begin() {
        let src = include_str!("connection.rs");
        let start = src
            .find("pub async fn handle_browser_ws(")
            .expect("handle_browser_ws must exist");
        let end = src[start..]
            .find("// =========================================================================")
            .map(|idx| start + idx)
            .expect("handle_browser_ws section must stay bounded by divider");
        let body = &src[start..end];
        assert!(
            !body.contains("msg_type: \"refresh\".to_string()"),
            "browser WS connect must not synthesize plaintext TypeRefresh after strict message-plane split"
        );
        assert!(
            !body.contains("msg_type: \"snapshot_begin\".to_string()"),
            "browser WS connect must not fake snapshot_begin without an actual omtc snapshot"
        );
    }

    #[test]
    fn initial_browser_status_keeps_transport_loss_recoverable() {
        assert_eq!(
            initial_browser_status("running", false),
            Some("offline"),
            "a disconnected omtc is recoverable and must not kill the browser terminal entry"
        );
        assert_eq!(initial_browser_status("starting", false), Some("offline"));
        assert_eq!(initial_browser_status("offline", false), Some("offline"));
        assert_eq!(initial_browser_status("running", true), None);
        assert_eq!(initial_browser_status("exited", false), Some("exited"));
        assert_eq!(initial_browser_status("error", false), Some("error"));
    }
}
