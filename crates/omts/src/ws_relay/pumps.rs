//! Read/write pumps shared by omtc and browser WebSocket connections.

use super::*;

/// Upper bound for any single WebSocket send. When a peer's TCP socket goes
/// half-open (NAT drop, network change, laptop sleep), `ws_sink.send(...)`
/// blocks inside the kernel waiting for an ACK that never comes — often
/// until the OS TCP timeout (~2 min). Because `tokio::select!` suspends
/// inside the awaited future, the ping branch below cannot fire either, so
/// the whole pump wedges and the browser silently stops receiving output
/// while the holder keeps accumulating data. A bounded send timeout lets us
/// detect this state in seconds, drop the stuck transport, and let the hub
/// re-establish cleanly. 5s is comfortably larger than any healthy RTT and
/// well below the 30s ping cadence, so normal traffic never hits it.
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn write_pump(
    mut ws_sink: futures_util::stream::SplitSink<WebSocket, Message>,
    mut rx: BrowserReceiver,
) {
    let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some(data) => {
                        match tokio::time::timeout(
                            WS_SEND_TIMEOUT,
                            ws_sink.send(Message::Binary(data)),
                        ).await {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => return,
                            Err(_) => {
                                tracing::warn!(
                                    "ws write_pump: send(binary) timed out after {:?}, dropping transport (half-open socket)",
                                    WS_SEND_TIMEOUT
                                );
                                return;
                            }
                        }
                    }
                    None => {
                        // Channel closed: close the WebSocket gracefully.
                        // Bound the close handshake too so a half-open socket
                        // cannot wedge shutdown.
                        let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws_sink.close()).await;
                        return;
                    }
                }
            }
            _ = ping_interval.tick() => {
                match tokio::time::timeout(
                    WS_SEND_TIMEOUT,
                    ws_sink.send(Message::Ping(vec![].into())),
                ).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return,
                    Err(_) => {
                        tracing::warn!(
                            "ws write_pump: send(ping) timed out after {:?}, dropping transport (half-open socket)",
                            WS_SEND_TIMEOUT
                        );
                        return;
                    }
                }
            }
        }
    }
}

/// Write pump for *client* WS connections. Unlike the shared browser pump,
/// this one drains `OutFrame` — so the takeover timeout path can push an
/// explicit close frame (with a specific code) ahead of the channel-close
/// sentinel. See `disconnect_client_with_close`.
pub(super) async fn client_write_pump(
    mut ws_sink: futures_util::stream::SplitSink<WebSocket, Message>,
    mut rx: mpsc::Receiver<OutFrame>,
) {
    let mut ping_interval = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some(OutFrame::Binary(data)) => {
                        match tokio::time::timeout(
                            WS_SEND_TIMEOUT,
                            ws_sink.send(Message::Binary(data.into())),
                        ).await {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => return,
                            Err(_) => {
                                tracing::warn!(
                                    "client_write_pump: send(binary) timed out after {:?}, dropping transport (half-open socket)",
                                    WS_SEND_TIMEOUT
                                );
                                return;
                            }
                        }
                    }
                    Some(OutFrame::Close { code, reason }) => {
                        tracing::info!(
                            "client_write_pump: sending explicit close (code={}, reason={:?})",
                            code, reason
                        );
                        let close_msg = Message::Close(Some(axum::extract::ws::CloseFrame {
                            code,
                            reason: reason.into(),
                        }));
                        let _ = tokio::time::timeout(
                            WS_SEND_TIMEOUT,
                            ws_sink.send(close_msg),
                        ).await;
                        return;
                    }
                    None => {
                        // Channel closed without an explicit close frame:
                        // close the WebSocket gracefully.
                        let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws_sink.close()).await;
                        return;
                    }
                }
            }
            _ = ping_interval.tick() => {
                match tokio::time::timeout(
                    WS_SEND_TIMEOUT,
                    ws_sink.send(Message::Ping(vec![].into())),
                ).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return,
                    Err(_) => {
                        tracing::warn!(
                            "client_write_pump: send(ping) timed out after {:?}, dropping transport (half-open socket)",
                            WS_SEND_TIMEOUT
                        );
                        return;
                    }
                }
            }
        }
    }
}

pub(super) async fn client_read_pump(
    mut ws_stream: futures_util::stream::SplitStream<WebSocket>,
    state: RelayContext,
    device_id: String,
    client_key: String,
    conn_epoch: i64,
    // Weak on purpose (codex round 7): the hub's map entry must stay the ONLY
    // strong sender at rest, so removing the entry (revoke / delete / same-key
    // replacement) still closes the channel and the write pump still drops the
    // transport. Per frame we upgrade; failure means the entry is gone and the
    // frame must not be dispatched (nor replied to) on this stale transport.
    conn_tx: tokio::sync::mpsc::WeakSender<OutFrame>,
) {
    // Multi-node (#197 §0.1.2): refresh the ownership row's last_seen on ANY
    // inbound frame — there is no dedicated device heartbeat (per-session
    // Class A heartbeats stop with the session), so idle devices ride on
    // the Pong answered for our 30s ping. Throttled to one write per 5s to
    // bound write amplification on busy devices.
    const LAST_SEEN_REFRESH_EVERY: Duration = Duration::from_secs(5);
    let mut last_seen_refresh = std::time::Instant::now()
        .checked_sub(LAST_SEEN_REFRESH_EVERY)
        .unwrap_or_else(std::time::Instant::now);

    loop {
        match tokio::time::timeout(Duration::from_secs(60), ws_stream.next()).await {
            Ok(Some(Ok(Message::Binary(data)))) => {
                if data.len() > 2 * 1024 * 1024 {
                    tracing::warn!(
                        "oversized message ({} bytes) from {}:{}",
                        data.len(),
                        device_id,
                        client_key
                    );
                    continue;
                }
                if last_seen_refresh.elapsed() >= LAST_SEEN_REFRESH_EVERY {
                    last_seen_refresh = std::time::Instant::now();
                    match state
                        .store
                        .refresh_device_last_seen(&device_id, conn_epoch)
                        .await
                    {
                        Ok(true) | Err(_) => {}
                        Ok(false) => {
                            // Epoch guard miss: a newer connection took over
                            // (possibly on another node). Stop refreshing and
                            // let the heartbeat self-check evict this zombie.
                            tracing::warn!(
                                "last_seen refresh missed for {}:{} — replaced by a newer connection",
                                device_id,
                                client_key
                            );
                        }
                    }
                }
                // Pass raw bytes directly — header parsed inside for routing.
                // The upgraded `conn_tx` is the connection's OWN sender
                // (captured at registration), so reply pinning inside the
                // dispatch is bound to the asking transport, not to whatever
                // the map currently holds (codex round 6). Upgrade failure
                // means the hub dropped this connection's entry — skip the
                // frame; the closed channel makes the write pump hang up.
                if let Some(conn_tx) = conn_tx.upgrade() {
                    state
                        .hub
                        .handle_client_message_for_conn(
                            &device_id,
                            &client_key,
                            conn_epoch,
                            Some(conn_tx),
                            &data,
                            &state.store,
                        )
                        .await;
                }
            }
            Ok(Some(Ok(Message::Pong(_)))) => {
                // Keepalive OK — and the online signal for an idle device
                // (see LAST_SEEN_REFRESH_EVERY above).
                if last_seen_refresh.elapsed() >= LAST_SEEN_REFRESH_EVERY {
                    last_seen_refresh = std::time::Instant::now();
                    let _ = state
                        .store
                        .refresh_device_last_seen(&device_id, conn_epoch)
                        .await;
                }
            }
            Ok(Some(Ok(Message::Text(_)))) => {
                // Legacy v2 clients (JSON text frames) — no longer supported.
                // Disconnect explicitly so the client sees a close instead of hanging.
                tracing::warn!(
                    "client {}:{} sent text frame — binary protobuf required (proto v3+). Disconnecting.",
                    device_id,
                    client_key
                );
                break;
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Err(_) => break,
            _ => {}
        }
    }

    // Cleanup: release the ownership row ONLY if this transport still owns
    // it (epoch guard — a replacement claim already moved it).
    if !state
        .store
        .release_device_connection(&device_id, conn_epoch)
        .await
        .unwrap_or(false)
    {
        tracing::debug!(
            "disconnect of {}:{} left the ownership row alone (taken over)",
            device_id,
            client_key
        );
    }
    // Sender-gated unregister (gitea#22): the release above `.await`s, and a
    // same-key re-registration may already hold this map slot (reconnect
    // faster than this teardown). The upgrade is only a LIVENESS hint (a
    // clone held elsewhere can keep the old channel alive past its entry);
    // the actual identity check is `same_channel` under the hub's write
    // lock — a replacement's entry carries a different channel, so the
    // removal is a no-op and the new registration survives. The DB epoch
    // cannot serve here: the row is deleted on disconnect and a fresh claim
    // re-numbers from 1, so an old epoch can legitimately match a
    // successor's after a full cycle.
    let my_tx = conn_tx.upgrade();
    if !state
        .hub
        .unregister_client_if_sender_current(&device_id, &client_key, my_tx.as_ref())
    {
        tracing::debug!(
            "disconnect of {}:{} left the hub entry alone (registration replaced)",
            device_id,
            client_key
        );
    }
    let still_connected = state.hub.is_client_connected(&device_id);
    tracing::info!(
        "client disconnected: {}:{} (other_clients_remain={})",
        device_id,
        client_key,
        still_connected
    );

    // Only notify browsers if NO other omtc transport remains for this device.
    // During takeover the replacement transport is already registered, so skip
    // the stale "client_disconnected" notification that would race with the
    // "device_reconnected" the new connection already sent.
    //
    // Deliberately NOT clearing durable activity here: a transport drop is
    // not a work-completion event, and this node's view can be stale across
    // nodes — a replacement omtc transport on another node may have already
    // replayed Active after taking over; writing idle from the dying
    // transport would overwrite the newer state (the omtc replays its local
    // activity right after reconnecting, which is the authoritative
    // correction). A session that genuinely exited while the transport was
    // down is settled by its exited status, not by the disconnect.
    if !still_connected {
        if let Ok(sessions) = state
            .store
            .list_terminal_sessions_by_device(&device_id)
            .await
        {
            for ts in sessions {
                let frame = encode_server_msg(&TerminalMessage {
                    msg_type: "client_disconnected".to_string(),
                    session_id: ts.id.clone(),
                    device_id: device_id.clone(),
                    status: ts.status,
                    ..Default::default()
                });
                if !frame.is_empty() {
                    let _ = state.hub.send_to_browser(&ts.id, frame);
                }
            }
        }
        state.hub.fire_disconnect(&device_id);
    }
}

pub(super) async fn browser_read_pump(
    mut ws_stream: futures_util::stream::SplitStream<WebSocket>,
    state: RelayContext,
    session_id: String,
    conn_id: String,
) {
    let transport_lost = loop {
        match tokio::time::timeout(Duration::from_secs(60), ws_stream.next()).await {
            Ok(Some(Ok(Message::Binary(data)))) => {
                if data.len() > 2 * 1024 * 1024 {
                    tracing::warn!(
                        "oversized browser message ({} bytes) for session {}",
                        data.len(),
                        session_id
                    );
                    continue;
                }
                // Pass raw bytes directly — header parsed inside for routing.
                state
                    .hub
                    .handle_browser_message_for_conn(&session_id, &conn_id, &data, &state.store)
                    .await;
            }
            Ok(Some(Ok(Message::Pong(_)))) => {}
            Ok(Some(Ok(Message::Text(_)))) => {
                // Legacy v2 browsers (JSON text frames) — no longer supported.
                tracing::warn!(
                    "browser conn={} for session {} sent text frame — binary protobuf required (proto v3+). Disconnecting.",
                    conn_id,
                    session_id
                );
                break false;
            }
            Ok(Some(Ok(Message::Close(frame)))) => {
                break frame.is_some_and(|frame| frame.code == CLOSE_REPLACE_RELAY);
            }
            Ok(None) | Ok(Some(Err(_))) | Err(_) => break true,
            _ => {}
        }
    };

    if transport_lost {
        state
            .hub
            .unregister_browser_transport_lost(&session_id, &conn_id);
    } else {
        state.hub.unregister_browser(&session_id, &conn_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // write_pump send timeout (#47 regression guard)
    //
    // We cannot instantiate a real `SplitSink<WebSocket, Message>` in a
    // unit test without an HTTP upgrade, so we guard the fix via two
    // invariants that together prevent regression:
    //   (a) the timeout constant is bounded (not accidentally removed or
    //       pushed above the 30s ping cadence, which would re-open the bug);
    //   (b) `tokio::time::timeout` around a pending send surfaces an error
    //       within the bound — the exact mechanism the pump relies on to
    //       evict half-open transports.
    // -----------------------------------------------------------------------

    #[test]
    fn ws_send_timeout_is_bounded_below_ping_cadence() {
        // Must be > 0 (instant return would starve healthy clients) and
        // must be < 30s (the ping cadence) so a single stuck send cannot
        // hide a half-open socket until after a missed ping.
        assert!(WS_SEND_TIMEOUT > Duration::from_millis(0));
        assert!(
            WS_SEND_TIMEOUT < Duration::from_secs(30),
            "WS_SEND_TIMEOUT must be < 30s ping cadence; got {:?}",
            WS_SEND_TIMEOUT
        );
    }

    #[tokio::test]
    async fn timeout_around_pending_send_elapses_within_bound() {
        // Simulate a send that never completes — same shape as a half-open
        // browser TCP socket wedging `ws_sink.send(...)`. The pump wraps
        // the send in `tokio::time::timeout(...)` and returns on elapse,
        // dropping the transport. We use a short timeout to keep the test
        // fast; the exercised API is identical.
        let pending = std::future::pending::<()>();
        let result = tokio::time::timeout(Duration::from_millis(50), pending).await;
        assert!(result.is_err(), "timeout must elapse on a pending send");
    }

    /// Codex round-8 follow-up: a SplitStream<WebSocket> cannot be built
    /// without a real upgrade, so the drop-based disconnect contract is
    /// pinned at the source level instead. client_read_pump must hold only
    /// a WeakSender, and connection.rs must hand it the downgraded handle —
    /// reintroducing a strong conn_tx clone would silently break every
    /// entry-removal disconnect (revoke / delete / same-key replacement).
    #[test]
    fn read_pump_holds_only_a_weak_sender() {
        let pumps = include_str!("pumps.rs");
        assert!(
            pumps.contains("conn_tx: tokio::sync::mpsc::WeakSender<OutFrame>"),
            "client_read_pump must take a WeakSender: a strong clone held across the \
             read loop keeps the channel alive after the hub drops the entry"
        );
        let connection = include_str!("connection.rs");
        assert!(
            connection.contains("conn_tx.downgrade()"),
            "handle_client_ws must downgrade the registration sender before \
             handing it to the read pump"
        );
    }

    /// 2026-09-17 working-status false negatives: transport CONNECT and
    /// DISCONNECT used to force-publish idle for every durable-active
    /// session. Every omts restart forgets `last_device_pid`, so the same
    /// omtc process reconnected as `same_process=false` and all its working
    /// sessions flipped to done until the next non-echo PTY output (minutes
    /// for a quiet claude session); on disconnect, a stale node could
    /// overwrite the Active replay of a node that had just taken over. The
    /// omtc replay after claim is the authoritative correction (a fresh
    /// process replays idle from its empty tracker) — server-side transport
    /// events must never touch the activity state themselves.
    #[test]
    fn transport_lifecycle_never_forces_session_activity() {
        // Split on section markers, but only within PRODUCTION code: the
        // test module below quotes the same comment strings, so strip it
        // first, and require each marker to be unique so a drift or a
        // duplicate cannot silently narrow the checked region.
        fn production_code(src: &str) -> &str {
            src.split("#[cfg(test)]").next().expect("non-test code")
        }
        fn unique_section<'a>(src: &'a str, marker: &str) -> (&'a str, &'a str) {
            let mut parts = production_code(src).split(marker);
            let first = parts.next().expect("section marker present");
            let rest = parts.next().unwrap_or("");
            assert!(
                parts.next().is_none(),
                "section marker {marker:?} must be unique in production code"
            );
            (first, rest)
        }
        let pumps = include_str!("pumps.rs");
        let (_, disconnect) = unique_section(
            pumps,
            "Only notify browsers if NO other omtc transport remains",
        );
        assert!(
            !disconnect.contains("publish_session_activity"),
            "the client disconnect path must not write session activity: a \
             dropped transport is not a work-completion event, and a stale \
             node's write can overwrite the Active replay of the node that \
             took over (seed via connection.rs instead; omtc replay corrects)"
        );
        let connection = include_str!("connection.rs");
        let (_, rebuild) = unique_section(connection, "Rebuild session routes from DB");
        assert!(
            !rebuild.contains("publish_session_activity")
                && !rebuild.contains("note_session_activity_marker"),
            "the route-rebuild path must not force idle on reconnect: an omts \
             restart makes every same-process omtc reconnect look like a new \
             process, and forcing idle there misreported working sessions as \
             done after every deploy"
        );
        assert!(
            rebuild.contains("rebuild_session_route_if_sender_current("),
            "route rebuild must go through the sender-gated atomic helper: the \
             route pin AND the durable-activity seed share one hub write lock, \
             so a same-key re-registration during the list `.await` cannot be \
             overwritten by the older transport's loop (gitea#22)"
        );
        let hub = include_str!("hub.rs");
        let helper = hub
            .split("fn rebuild_session_route_if_sender_current")
            .nth(1)
            .expect("rebuild_session_route_if_sender_current must exist");
        assert!(
            helper
                .contains("seed_session_activity_locked(&mut inner, session_id, activity_active)"),
            "the atomic rebuild helper must seed the memo with the durable \
             activity truth in the SAME lock section as the route pin"
        );
    }
}
