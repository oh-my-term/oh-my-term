//! Browser registry and frame delivery: browser WS registration/unregistration,
//! send/broadcast paths with overflow detach, offline-status synthesis, and
//! device-reconnect notification.

use super::*;

impl RelayHub {
    // -----------------------------------------------------------------------
    // Browser management
    // -----------------------------------------------------------------------

    /// Register a browser viewer for `session_id` bound to a specific
    /// `user_id`. Production callers MUST use
    /// [`RelayHub::register_browser_verified`] instead — it also records the
    /// auth snapshot the heartbeat tick re-checks (P0-2). This legacy form
    /// is not auth-rechecked (kept for test helpers).
    pub fn register_browser_as_user(
        &self,
        session_id: &str,
        user_id: &str,
    ) -> (String, BrowserReceiver) {
        self.register_browser_inner(session_id, user_id, None)
    }

    /// Production browser registration: binds the user_id (logout sweep,
    /// B3) AND the auth snapshot (role + auth_version) admitted at the
    /// post-upgrade recheck. The heartbeat tick re-checks every verified
    /// browser against the DB and closes mismatches — that is what makes a
    /// revocation performed on ANY node take effect on EVERY node within
    /// one tick.
    pub fn register_browser_verified(
        &self,
        session_id: &str,
        user_id: &str,
        expected_role: &str,
        expected_auth_version: u64,
    ) -> (String, BrowserReceiver) {
        self.register_browser_inner(
            session_id,
            user_id,
            Some(BrowserAuthExpectation {
                role: expected_role.to_string(),
                auth_version: expected_auth_version,
            }),
        )
    }

    fn register_browser_inner(
        &self,
        session_id: &str,
        user_id: &str,
        expected_auth: Option<BrowserAuthExpectation>,
    ) -> (String, BrowserReceiver) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let conn_id = COUNTER.fetch_add(1, Ordering::Relaxed).to_string();

        let (raw_tx, rx) = mpsc::channel(4096);
        let (overflow, overflow_rx) = tokio::sync::watch::channel(false);
        let tx = BrowserSender {
            tx: raw_tx,
            overflow,
            budget: Arc::new(tokio::sync::Semaphore::new(BROWSER_QUEUE_BYTES)),
        };
        let entry = BrowserEntry {
            tx,
            last_relay_probe: None,
            user_id: user_id.to_string(),
            channel_id: None,
            keep_active_p2p: false,
            expected_auth,
            sender_id: 0,
        };
        let mut inner = self.inner.write().unwrap();
        inner
            .browsers
            .entry(session_id.to_string())
            .or_default()
            .insert(conn_id.clone(), entry);
        Self::refresh_observer_metrics_locked(&inner, session_id);
        (conn_id, BrowserReceiver(rx, overflow_rx))
    }

    /// Register a browser viewer for `session_id` WITHOUT a user binding.
    /// Kept as a thin wrapper around `register_browser_as_user` so the
    /// pre-B3 test helpers compile unchanged. Anonymous entries are NOT
    /// eligible for `disconnect_browsers_for_user` — anything created this
    /// way stays alive across a logout, which is exactly what the legacy
    /// hub-unit tests want.
    pub fn register_browser(&self, session_id: &str) -> (String, BrowserReceiver) {
        self.register_browser_as_user(session_id, "")
    }

    /// Drop all browser WS entries whose owning `user_id` matches. Returns
    /// the number of entries removed. Dropping the sender closes the
    /// downstream write pump's channel, which in turn closes the WS. Used
    /// by logout (B3) to revoke browser streams the instant the session
    /// cookie is invalidated.
    pub fn disconnect_browsers_for_user(&self, user_id: &str) -> usize {
        self.disconnect_browsers_filtered(user_id, None)
    }

    /// Generation-scoped variant (#239 R9 review round 4): disconnect only
    /// channels whose registered auth expectation is EXACTLY
    /// `auth_version`. Used by the logout path when the auth-fail budget
    /// forbids the DB re-check and only the JWT claims are available: a
    /// stale/revoked token (old auth_version) then cannot close channels
    /// of a NEWER generation — rate-limiting must not broaden
    /// authorization. Fully-validated callers use
    /// [`RelayHub::disconnect_browsers_for_user`], which sweeps every
    /// generation.
    pub fn disconnect_browsers_for_user_auth_version(
        &self,
        user_id: &str,
        auth_version: u64,
    ) -> usize {
        self.disconnect_browsers_filtered(user_id, Some(auth_version))
    }

    fn disconnect_browsers_filtered(&self, user_id: &str, auth_version: Option<u64>) -> usize {
        if user_id.is_empty() {
            // Defensive: never kick anonymous entries by an empty user_id
            // lookup — that would nuke every in-flight browser WS.
            return 0;
        }
        let matches = |entry: &BrowserEntry| {
            if entry.user_id != user_id {
                return false;
            }
            match auth_version {
                None => true,
                Some(v) => entry
                    .expected_auth
                    .as_ref()
                    .is_some_and(|e| e.auth_version == v),
            }
        };
        let mut removed = 0;
        let mut inner = self.inner.write().unwrap();
        let mut to_detach = Vec::new();
        for (session_id, conn_map) in inner.browsers.iter() {
            for (conn_id, entry) in conn_map.iter() {
                if matches(entry) {
                    to_detach.push((session_id.clone(), conn_id.clone()));
                }
            }
        }
        for (session_id, state) in &inner.p2p {
            for (conn_id, viewer) in &state.suspended {
                if viewer.user_id == user_id
                    && auth_version.is_none_or(|v| viewer.auth.auth_version == v)
                {
                    to_detach.push((session_id.clone(), conn_id.clone()));
                }
            }
        }
        // #208 §5.6 review (B3): this path used to bypass the p2p
        // revocation that unregister_browser does — a logout must revoke
        // too. Consume the revoke info while we still hold the lock (the
        // detach below erases the sender_id), fire the frames after.
        let mut revokes = Vec::new();
        for (session_id, conn_id) in &to_detach {
            if let Some(sender_id) =
                Self::take_p2p_revoke_info_locked(&mut inner, session_id, conn_id)
            {
                let tx =
                    Self::prepare_p2p_revoke_locked(&mut inner, session_id, conn_id, sender_id);
                revokes.push((session_id.clone(), conn_id.clone(), sender_id, tx));
            }
        }
        for (session_id, conn_id) in &to_detach {
            if Self::detach_browser_conn_locked(&mut inner, session_id, conn_id) {
                metrics::observe_ws_disconnect();
            }
            inner.prune_expired_observer_channels(session_id);
            Self::refresh_observer_metrics_locked(&inner, session_id);
            removed += 1;
        }
        drop(inner);
        for (session_id, conn_id, sender_id, tx) in revokes {
            Self::send_p2p_revoke(&session_id, &conn_id, sender_id, tx);
        }
        removed
    }

    /// Snapshot of verified browser connections for the heartbeat tick's
    /// auth re-check: (session_id, conn_id, user_id, expected_role,
    /// expected_auth_version). Legacy/anonymous entries are skipped —
    /// they carry no expectation to compare against.
    pub fn verified_browser_snapshot(&self) -> Vec<(String, String, String, String, u64)> {
        let inner = self.inner.read().unwrap();
        inner
            .browsers
            .iter()
            .flat_map(|(session_id, conn_map)| {
                conn_map.iter().filter_map(|(conn_id, entry)| {
                    entry.expected_auth.as_ref().map(|exp| {
                        (
                            session_id.clone(),
                            conn_id.clone(),
                            entry.user_id.clone(),
                            exp.role.clone(),
                            exp.auth_version,
                        )
                    })
                })
            })
            .chain(inner.p2p.iter().flat_map(|(session_id, state)| {
                state.suspended.iter().map(|(conn_id, viewer)| {
                    (
                        session_id.clone(),
                        conn_id.clone(),
                        viewer.user_id.clone(),
                        viewer.auth.role.clone(),
                        viewer.auth.auth_version,
                    )
                })
            }))
            .collect()
    }

    pub fn unregister_browser(&self, session_id: &str, conn_id: &str) {
        self.detach_browser(session_id, conn_id, false);
    }

    pub(super) fn unregister_browser_transport_lost(&self, session_id: &str, conn_id: &str) {
        self.detach_browser(session_id, conn_id, true);
    }

    fn detach_browser(&self, session_id: &str, conn_id: &str, transport_lost: bool) {
        let mut inner = self.inner.write().unwrap();
        let suspended = transport_lost && Self::suspend_p2p_locked(&mut inner, session_id, conn_id);
        let revoke = if suspended {
            None
        } else {
            Self::take_p2p_revoke_info_locked(&mut inner, session_id, conn_id).map(|sender_id| {
                let tx =
                    Self::prepare_p2p_revoke_locked(&mut inner, session_id, conn_id, sender_id);
                (sender_id, tx)
            })
        };
        let device_id = inner
            .session_routes
            .get(session_id)
            .map(|route| route.device_id.clone())
            .unwrap_or_default();
        let channel_id = inner
            .browsers
            .get(session_id)
            .and_then(|session_map| session_map.get(conn_id))
            .and_then(|entry| entry.channel_id.clone());
        Self::detach_browser_conn_locked(&mut inner, session_id, conn_id);
        inner.prune_expired_observer_channels(session_id);
        let recovery_window_started = channel_id
            .as_ref()
            .and_then(|channel_id| {
                inner
                    .observer_channels
                    .get(session_id)
                    .and_then(|channel_map| channel_map.get(channel_id))
            })
            .map(|channel| channel.conn_id.is_none() && channel.expires_at.is_some())
            .unwrap_or(false);
        metrics::observe_ws_disconnect();
        Self::refresh_observer_metrics_locked(&inner, session_id);
        tracing::info!(
            "browser disconnected: session_id={} conn_id={} device_id={} channel_id={} recovery_window_started={}",
            session_id,
            conn_id,
            device_id,
            channel_id.as_deref().unwrap_or(""),
            recovery_window_started,
        );
        drop(inner);
        if suspended {
            self.schedule_p2p_resume_expiry(session_id, conn_id);
        } else if let Some((sender_id, tx)) = revoke {
            Self::send_p2p_revoke(session_id, conn_id, sender_id, tx);
        }
    }

    // -----------------------------------------------------------------------
    // Message sending
    // -----------------------------------------------------------------------

    /// Clone the CURRENT outbound sender for this exact (device, key) —
    /// r3 #2 (fix round): a caller that must pin two sends to one omtc
    /// transport epoch (the P2P lease notice and its SIGNAL) clones the
    /// sender once and enqueues both frames through it. A same-key
    /// reconnect that replaces the map entry afterwards cannot split the
    /// pair anymore: the clone still points at the epoch that was current
    /// when it was taken.
    pub(crate) fn client_tx_for(
        &self,
        device_id: &str,
        client_key: &str,
    ) -> Option<mpsc::Sender<OutFrame>> {
        let inner = self.inner.read().unwrap();
        let tx = inner.clients.get(device_id)?.get(client_key)?.tx.clone();
        Some(tx)
    }

    /// Send raw binary frame to a specific client. If `client_key` is empty
    /// or not found, falls back to the first available client for the device
    /// (matching Go behaviour for "create" messages and empty client_key).
    pub fn send_to_client(
        &self,
        device_id: &str,
        client_key: &str,
        frame: Vec<u8>,
    ) -> Result<(), String> {
        let inner = self.inner.read().unwrap();
        let device_map = inner
            .clients
            .get(device_id)
            .ok_or_else(|| format!("no clients for device {}", device_id))?;

        // Try explicit client_key first.
        if !client_key.is_empty() {
            if let Some(entry) = device_map.get(client_key) {
                return entry
                    .tx
                    .try_send(OutFrame::Binary(frame))
                    .map_err(|e| format!("send failed: {}", e));
            }
        }

        // Fall back to first client when client_key is empty or not found.
        if let Some(entry) = device_map.values().next() {
            return entry
                .tx
                .try_send(OutFrame::Binary(frame))
                .map_err(|e| format!("send failed: {}", e));
        }

        Err(format!("client {}:{} not found", device_id, client_key))
    }

    pub(super) async fn resolve_browser_session_route(
        &self,
        session_id: &str,
        store: &omts_storage::Store,
    ) -> Option<(String, String)> {
        let (device_id, client_key) = self.get_session_route(session_id);
        if !device_id.is_empty() {
            return Some((device_id, client_key));
        }

        let session = store.get_terminal_session_unscoped(session_id).await.ok()?;
        let device_id = session.device_id;
        let client_key = self.client_key_for_device(&device_id).unwrap_or_default();
        if !client_key.is_empty() {
            // Last-page frozen view: a route installed for a DEAD row only
            // ever serves the cached-page refresh — the choke point in
            // forward_to_client_or_notify_offline refuses the rest.
            let frozen = matches!(session.status.as_str(), "exited" | "lost" | "error");
            self.set_session_route_frozen(session_id, &device_id, &client_key, frozen);
        }
        Some((device_id, client_key))
    }

    pub(super) fn send_offline_status_to_browser(&self, session_id: &str, device_id: &str) {
        let frame = encode_server_msg(&TerminalMessage {
            msg_type: "status".to_string(),
            session_id: session_id.to_string(),
            device_id: device_id.to_string(),
            status: "offline".to_string(),
            ..Default::default()
        });
        if !frame.is_empty() {
            let _ = self.send_to_browser(session_id, frame);
        }
    }

    pub(super) fn forward_to_client_or_notify_offline(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        frame: Vec<u8>,
        frozen_allowed: bool,
    ) -> bool {
        // Last-page frozen view (design review F15, codex P1-1): a browser
        // attached to a DEAD row gets exactly the cached-page read chain —
        // the E2E handshake (auth/rekey) and the refresh request. Nothing
        // else may reach the device under this route (input, creates,
        // resizes, file ops, P2P). Refuse with a typed error so a
        // misbehaving/legacy page is told, not left hanging.
        if self.route_is_frozen(session_id) && !frozen_allowed {
            let reply = encode_server_msg(&TerminalMessage {
                msg_type: "error".to_string(),
                session_id: session_id.to_string(),
                status: "session_closed_readonly".to_string(),
                ..Default::default()
            });
            if !reply.is_empty() {
                let _ = self.send_to_browser(session_id, reply);
            }
            return false;
        }
        match self.send_to_client(device_id, client_key, frame) {
            Ok(()) => true,
            Err(_) => {
                self.send_offline_status_to_browser(session_id, device_id);
                false
            }
        }
    }

    /// Forward a bandwidth-throttled frame after `delay` — from a spawned
    /// task, NEVER by sleeping on the WS read pump (that would stall the
    /// browser's terminal input behind a file chunk). Returns false when the
    /// hub has no self-arc (plain-new test hub); the caller then forwards
    /// immediately. The caller MUST hold a queued-bytes reservation
    /// (`file_gate.try_reserve_queued`) for the frame first — released here
    /// once the parked frame is finally handed off (gitea#24 S3).
    pub(super) fn spawn_delayed_to_client(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        frame: Vec<u8>,
        delay: std::time::Duration,
        reservation: crate::file_relay::QueuedFrame,
    ) -> bool {
        let Some(hub) = self.hub_arc() else {
            return false;
        };
        let session_id = session_id.to_string();
        let device_id = device_id.to_string();
        let client_key = client_key.to_string();
        tokio::spawn(async move {
            let _reservation = reservation;
            tokio::time::sleep(delay).await;
            // File-frame resume: frozen routes refuse file ops entirely, so
            // this parked frame can only belong to a live route — pass false
            // (a frozen race just lands the typed refusal, same as pre-park).
            let _ = hub.forward_to_client_or_notify_offline(
                &session_id,
                &device_id,
                &client_key,
                frame,
                false,
            );
        });
        true
    }

    /// Send raw binary frame to the exact omtc transport selected by
    /// `client_key`. Unlike `send_to_client`, this never falls back to another
    /// connected omtc for the same device.
    pub fn send_to_client_exact(
        &self,
        device_id: &str,
        client_key: &str,
        frame: Vec<u8>,
    ) -> Result<(), String> {
        let inner = self.inner.read().unwrap();
        let device_map = inner
            .clients
            .get(device_id)
            .ok_or_else(|| format!("no clients for device {}", device_id))?;
        let entry = device_map
            .get(client_key)
            .ok_or_else(|| format!("client {}:{} not found", device_id, client_key))?;
        entry
            .tx
            .try_send(OutFrame::Binary(frame))
            .map_err(|e| format!("send failed: {}", e))
    }

    /// Broadcast raw binary frame to ALL browsers viewing `session_id`.
    /// If a browser's buffer is full, removes it from the hub (dropping the
    /// sender closes the write pump channel, which closes the WebSocket —
    /// forcing the browser to reconnect and get a fresh snapshot).
    pub fn send_to_browser(&self, session_id: &str, frame: Vec<u8>) -> Result<(), String> {
        let frame: axum::body::Bytes = frame.into();
        self.buffer_observer_frame(session_id, &frame);
        // #208 broadcast filter: kv>0 data frames are delivered to
        // P2P-active conns directly by omtc's fan-out — relaying them here
        // too would burn the server bandwidth this feature saves. kv=0
        // control frames (acks, hints) always pass.
        let p2p_filtered = decode_frame(&frame)
            .map(|(header, _)| header.kv > 0)
            .unwrap_or(false);
        // §7 delivery counters: kv>0 session bytes relayed vs the bytes the
        // P2P-active filter skipped. Full/Closed queues do not count — they
        // are delivery failures, not savings.
        let frame_bytes = if p2p_filtered { frame.len() } else { 0 };
        let mut overflowed: Vec<String> = Vec::new();
        {
            let inner = self.inner.read().unwrap();
            let session_map = match inner.browsers.get(session_id) {
                Some(m) => m,
                None => return Ok(()), // no browsers — not an error
            };
            for (conn_id, entry) in session_map.iter() {
                if p2p_filtered
                    && entry.sender_id != 0
                    && inner
                        .p2p
                        .get(session_id)
                        .and_then(|s| s.viewers.get(&entry.sender_id))
                        .is_some_and(|v| v.active)
                {
                    metrics::inc_p2p_relay_bytes_filtered(frame_bytes);
                    continue;
                }
                match entry.tx.try_send(frame.clone()) {
                    Ok(()) => {
                        if p2p_filtered {
                            metrics::inc_p2p_relay_bytes(frame.len());
                        }
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        tracing::warn!(
                            "send_to_browser: buffer full for session {} conn {}, closing connection",
                            session_id,
                            conn_id
                        );
                        overflowed.push(conn_id.clone());
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        // Browser is already closing — will be cleaned up by unregister_browser.
                    }
                }
            }
        }
        if !overflowed.is_empty() {
            let mut inner = self.inner.write().unwrap();
            for conn_id in &overflowed {
                if Self::detach_browser_conn_locked(&mut inner, session_id, conn_id) {
                    metrics::observe_ws_disconnect();
                }
            }
            inner.prune_expired_observer_channels(session_id);
            Self::refresh_observer_metrics_locked(&inner, session_id);
        }
        Ok(())
    }

    fn buffer_observer_frame(&self, session_id: &str, frame: &[u8]) {
        let Ok((header, _body)) = decode_frame(frame) else {
            return;
        };
        if header.kv == 0 || header.seq == 0 {
            return;
        }
        // #208 ring degradation (design record §5.2): a session that has ever
        // had a P2P-active viewer no longer buffers server-side at all — its
        // resume path is unconditionally SNAPSHOT_REQUIRED, which kills the
        // hole-y-stream / stale-replay / rollback hazard class in one stroke.
        if self.p2p_ring_degraded(session_id) {
            return;
        }
        let mut inner = self.inner.write().unwrap();
        inner.prune_expired_observer_channels(session_id);
        let has_channels = inner
            .observer_channels
            .get(session_id)
            .map(|channels| !channels.is_empty())
            .unwrap_or(false);
        if !has_channels {
            return;
        }
        let evictions = inner
            .observer_streams
            .entry(session_id.to_string())
            .or_insert_with(SessionObserverStream::new)
            .push(header.seq, frame.to_vec());
        metrics::observe_buffer_evictions(evictions);
        Self::refresh_observer_metrics_locked(&inner, session_id);
    }

    /// Broadcast a raw frame to browser connections owned by `user_id`.
    pub fn broadcast_to_browsers_for_user(&self, user_id: &str, frame: Vec<u8>) {
        if user_id.is_empty() {
            return;
        }

        let frame: axum::body::Bytes = frame.into();
        let mut overflowed: Vec<(String, String)> = Vec::new();
        {
            let inner = self.inner.read().unwrap();
            for (session_id, session_map) in inner.browsers.iter() {
                for (conn_id, entry) in session_map.iter() {
                    if entry.user_id != user_id {
                        continue;
                    }
                    match entry.tx.try_send(frame.clone()) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            overflowed.push((session_id.clone(), conn_id.clone()));
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                    }
                }
            }
        }
        if !overflowed.is_empty() {
            let mut inner = self.inner.write().unwrap();
            for (sid, cid) in &overflowed {
                if Self::detach_browser_conn_locked(&mut inner, sid, cid) {
                    metrics::observe_ws_disconnect();
                }
                inner.prune_expired_observer_channels(sid);
                Self::refresh_observer_metrics_locked(&inner, sid);
            }
        }
    }

    /// Echo a probe to its own connection. It is never replayed or sent to omtc.
    pub(super) fn echo_relay_probe(&self, session_id: &str, conn_id: &str, nonce: &str) {
        if nonce.len() != 24 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return;
        }
        let mut inner = self.inner.write().unwrap();
        let Some(entry) = inner
            .browsers
            .get_mut(session_id)
            .and_then(|s| s.get_mut(conn_id))
        else {
            return;
        };
        let now = Instant::now();
        if entry
            .last_relay_probe
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(200))
        {
            return;
        }
        entry.last_relay_probe = Some(now);
        let header = omt_common::proto::Header {
            sid: session_id.into(),
            r#type: MsgType::TypeRelayProbe as i32,
            req_id: nonce.into(),
            ..Default::default()
        };
        if let Ok(frame) = omt_common::proto::encode_frame(&header, &[]) {
            let _ = entry.tx.try_send(frame.into());
        }
    }

    /// Send raw binary frame to a specific browser connection (by conn_id), not broadcast.
    pub fn send_to_browser_conn(
        &self,
        session_id: &str,
        conn_id: &str,
        frame: Vec<u8>,
    ) -> Result<(), String> {
        let inner = self.inner.read().unwrap();
        let session_map = match inner.browsers.get(session_id) {
            Some(m) => m,
            None => return Err("no browsers for session".to_string()),
        };
        let result = match session_map.get(conn_id) {
            Some(entry) => entry
                .tx
                .try_send(frame.into())
                .map_err(|e| format!("send failed: {}", e)),
            None => return Err(format!("conn {} not found", conn_id)),
        };
        drop(inner);
        if result.is_err() {
            self.unregister_browser(session_id, conn_id);
        }
        result
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Notify all browsers watching sessions for `device_id` that the device
    /// has reconnected. Removes any browser connections whose buffers are full.
    ///
    /// `same_process`: the reconnecting omtc carries the same pid (and thus
    /// the same in-memory E2E session keys) as the previous registration —
    /// browsers may keep their WebSocket. Carried in the existing Class B
    /// `header.status` field (`device_reconnected` bodies must stay empty).
    pub(super) fn notify_browsers_device_reconnected(&self, device_id: &str, same_process: bool) {
        let mut overflowed: Vec<(String, String)> = Vec::new();
        {
            let inner = self.inner.read().unwrap();
            // Find session_ids routed to this device.
            let session_ids: Vec<String> = inner
                .session_routes
                .iter()
                .filter(|(_, r)| r.device_id == device_id)
                .map(|(sid, _)| sid.clone())
                .collect();

            for session_id in session_ids {
                if let Some(session_map) = inner.browsers.get(&session_id) {
                    let frame: axum::body::Bytes = encode_server_msg(&TerminalMessage {
                        msg_type: "device_reconnected".to_string(),
                        session_id: session_id.clone(),
                        device_id: device_id.to_string(),
                        status: if same_process {
                            "same_process".to_string()
                        } else {
                            String::new()
                        },
                        ..Default::default()
                    })
                    .into();
                    if frame.is_empty() {
                        continue;
                    }
                    for (conn_id, entry) in session_map.iter() {
                        if let Err(mpsc::error::TrySendError::Full(_)) =
                            entry.tx.try_send(frame.clone())
                        {
                            tracing::warn!(
                                "notify_browsers_device_reconnected: buffer full for session {} conn {}, closing",
                                session_id,
                                conn_id
                            );
                            overflowed.push((session_id.clone(), conn_id.clone()));
                        }
                    }
                }
            }
        }
        if !overflowed.is_empty() {
            let mut inner = self.inner.write().unwrap();
            for (session_id, conn_id) in &overflowed {
                if Self::detach_browser_conn_locked(&mut inner, session_id, conn_id) {
                    metrics::observe_ws_disconnect();
                }
                inner.prune_expired_observer_channels(session_id);
                Self::refresh_observer_metrics_locked(&inner, session_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn frozen_route_refuses_everything_at_the_choke_point() {
        // Last-page frozen view (feature train 2026-10): a route installed
        // for a DEAD row must refuse browser→client frames even with a
        // live device connection — only the cached-page refresh path may
        // pass, and that is enforced here, not per-arm.
        let hub = crate::ws_relay::test_support::test_hub();
        let _rx = hub.register_client("dev-frozen", "1", "127.0.0.1:1", "t", "t");
        hub.set_session_route_frozen("sid-dead", "dev-frozen", "1", true);
        assert!(hub.route_is_frozen("sid-dead"));

        let frame = vec![0u8; 8];
        assert!(
            !hub.forward_to_client_or_notify_offline("sid-dead", "dev-frozen", "1", frame, false),
            "frozen route must refuse the forward"
        );
        // Codex P1-1: the cached-page read chain — the E2E auth handshake
        // and the refresh request — is exactly what a frozen route EXISTS
        // to serve; refusing those blocked the whole feature.
        assert!(
            hub.forward_to_client_or_notify_offline(
                "sid-dead",
                "dev-frozen",
                "1",
                vec![0u8; 8],
                true
            ),
            "frozen route must let the auth/refresh chain through"
        );

        // A live route on the same hub still forwards.
        hub.set_session_route("sid-live", "dev-frozen", "1");
        assert!(!hub.route_is_frozen("sid-live"));
        assert!(hub.forward_to_client_or_notify_offline(
            "sid-live",
            "dev-frozen",
            "1",
            vec![0u8; 8],
            false
        ));
    }

    use super::*;
    use crate::ws_relay::test_support::*;

    #[test]
    fn send_to_client_delivers() {
        let hub = test_hub();
        let mut rx = hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        let frame = vec![1u8, 2, 3, 4];
        hub.send_to_client("dev1", "key1", frame.clone()).unwrap();
        let received = rx.try_recv().expect("should receive frame");
        assert_eq!(received, OutFrame::Binary(frame));
    }

    #[test]
    fn send_to_client_exact_does_not_fallback_to_other_omtc_key() {
        let hub = test_hub();
        let mut rx_b = hub.register_client("dev1", "key-b", "127.0.0.1", "2.0.0", "linux");
        let frame = vec![4u8, 3, 2, 1];

        let result = hub.send_to_client_exact("dev1", "key-a", frame);

        assert!(result.is_err(), "exact send must reject absent client_key");
        assert!(
            rx_b.try_recv().is_err(),
            "exact send must not fallback to another omtc key"
        );
    }

    #[test]
    fn send_to_browser_delivers() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (_conn_id, mut browser_rx) = hub.register_browser("sess1");
        let frame = vec![10u8, 20, 30];
        hub.send_to_browser("sess1", frame.clone()).unwrap();
        let received = browser_rx.try_recv().expect("should receive frame");
        assert_eq!(received, frame);
    }

    #[test]
    fn device_reconnected_frame_carries_same_process_in_header_status() {
        let hub = test_hub();
        hub.register_client("dev1", "111", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess1", "dev1", "111");
        let (_conn_id, mut browser_rx) = hub.register_browser("sess1");

        hub.notify_browsers_device_reconnected("dev1", true);
        let frame = browser_rx.try_recv().expect("browser should be notified");
        let (header, body) = omt_common::proto::decode_frame(&frame).unwrap();
        assert_eq!(
            omt_common::proto::msg_type_to_str(
                omt_common::proto::MsgType::try_from(header.r#type).unwrap()
            ),
            "device_reconnected"
        );
        assert_eq!(header.status, "same_process");
        assert!(
            body.is_empty(),
            "device_reconnected is Class B: body must stay empty"
        );

        hub.notify_browsers_device_reconnected("dev1", false);
        let frame = browser_rx.try_recv().expect("browser should be notified");
        let (header, body) = omt_common::proto::decode_frame(&frame).unwrap();
        assert_eq!(
            header.status, "",
            "same_process=false must leave status empty (legacy byte-for-byte behavior)"
        );
        assert!(body.is_empty());
    }

    #[test]
    fn send_to_disconnected_client_returns_err() {
        let hub = test_hub();
        let result = hub.send_to_client("nonexistent", "key1", vec![1, 2, 3]);
        assert!(result.is_err());
    }

    #[test]
    fn register_browser_returns_unique_conn_id() {
        let hub = test_hub();
        let (conn_id1, _rx1) = hub.register_browser("sess1");
        let (conn_id2, _rx2) = hub.register_browser("sess1");
        assert_ne!(conn_id1, conn_id2);
    }

    #[test]
    fn send_to_browser_no_browsers_ok() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        // No browser registered — should return Ok(())
        let result = hub.send_to_browser("sess1", vec![1, 2, 3]);
        assert!(result.is_ok());
    }

    #[test]
    fn send_to_browser_conn_targeted() {
        let hub = test_hub();
        let (conn_id1, mut rx1) = hub.register_browser("sess1");
        let (_conn_id2, mut rx2) = hub.register_browser("sess1");
        let frame = vec![42u8, 43, 44];
        // Send only to conn_id1
        hub.send_to_browser_conn("sess1", &conn_id1, frame.clone())
            .unwrap();
        assert_eq!(rx1.try_recv().expect("conn1 should receive"), frame);
        assert!(rx2.try_recv().is_err(), "conn2 should receive nothing");
    }

    #[test]
    fn relay_probe_replies_only_to_originating_viewer_with_a_rate_limit() {
        let hub = test_hub();
        let (conn, mut target) = hub.register_browser("sess1");
        let (_other, mut neighbor) = hub.register_browser("sess1");
        hub.echo_relay_probe("sess1", &conn, "invalid");
        assert!(target.try_recv().is_err());

        let nonce = "0123456789abcdef01234567";
        hub.echo_relay_probe("sess1", &conn, nonce);
        let frame = target.try_recv().unwrap();
        let (header, body) = omt_common::proto::decode_frame(&frame).unwrap();
        assert_eq!(header.r#type, MsgType::TypeRelayProbe as i32);
        assert_eq!(header.sid, "sess1");
        assert_eq!(header.req_id, nonce);
        assert!(body.is_empty());
        assert!(neighbor.try_recv().is_err());
        hub.echo_relay_probe("sess1", &conn, nonce);
        assert!(target.try_recv().is_err());
    }

    #[tokio::test]
    async fn concurrent_send_to_browsers_no_starvation() {
        let hub = Arc::new(test_hub());
        // Register client and set route
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        // Register 10 browsers
        let mut _rxs = Vec::new();
        for _ in 0..10 {
            let (_conn_id, rx) = hub.register_browser("sess1");
            _rxs.push(rx);
        }
        // Send 100 messages concurrently from multiple tasks
        let mut handles = Vec::new();
        for i in 0..100u8 {
            let hub = hub.clone();
            let handle = tokio::spawn(async move {
                hub.send_to_browser("sess1", vec![i]).unwrap();
            });
            handles.push(handle);
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::future::join_all(handles),
        )
        .await;
        assert!(result.is_ok(), "concurrent send_to_browser stalled");
    }

    #[test]
    fn takeover_preserves_browsers() {
        let hub = test_hub();
        // Register first client and set a session route to it.
        hub.register_client("dev1", "key-1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess-1", "dev1", "key-1");
        // Register a browser for the session.
        let (_conn_id, mut browser_rx) = hub.register_browser("sess-1");
        // Takeover: register second client for same device.
        hub.register_client("dev1", "key-2", "127.0.0.1", "2.0.0", "linux");
        // Update the session route to the new client key.
        hub.set_session_route("sess-1", "dev1", "key-2");
        // Browser delivery should still work after route update.
        let frame = vec![7u8, 8, 9];
        hub.send_to_browser("sess-1", frame.clone()).unwrap();
        let received = browser_rx
            .try_recv()
            .expect("browser should still receive after takeover");
        assert_eq!(received, frame);
    }

    #[test]
    fn unregister_browser_stops_delivery() {
        let hub = test_hub();
        let (conn_id, _rx) = hub.register_browser("sess-1");
        // Unregister the browser — drops its Sender.
        hub.unregister_browser("sess-1", &conn_id);
        // send_to_browser with no remaining browsers returns Ok (not an error).
        let result = hub.send_to_browser("sess-1", vec![1, 2, 3]);
        assert!(
            result.is_ok(),
            "send_to_browser with no browsers should be Ok"
        );
    }

    #[test]
    fn observer_metrics_survive_browser_cleanup_after_route_removal() {
        let hub = test_hub();
        let session_id = format!("sess-metrics-{}", uuid::Uuid::new_v4());
        let device_id = format!("dev-metrics-{}", uuid::Uuid::new_v4());

        hub.set_session_route(&session_id, &device_id, "key-1");
        let (conn_id, _rx) = hub.register_browser(&session_id);

        hub.remove_session_route(&session_id);
        hub.unregister_browser(&session_id, &conn_id);

        let rendered = crate::metrics::render();

        assert!(
            rendered.contains("\nomt_observer_ws_disconnect_total "),
            "disconnect counter should still count cleanups whose route is already gone: {rendered}"
        );
        assert!(
            rendered.contains("\nomt_observer_channel_live 0"),
            "channel_live gauge should be re-aggregated to zero, not left stale: {rendered}"
        );
        // release#2: neither identifier may ever become a label — both are
        // unbounded cardinality and both leak identifiers to scrapers.
        assert!(
            !rendered.contains(&format!("session_id=\"{session_id}\"")),
            "session_id must never appear as a metric label: {rendered}"
        );
        assert!(
            !rendered.contains(&format!("device_id=\"{device_id}\"")),
            "device_id must never appear as a metric label: {rendered}"
        );
    }

    #[test]
    fn relay_different_frame_types_all_forwarded() {
        let hub = test_hub();
        let (_conn_id, mut rx) = hub.register_browser("sess1");
        let frames: Vec<Vec<u8>> = vec![
            vec![0x01, 0x02],
            vec![0xAA, 0xBB, 0xCC],
            vec![0xFF],
            vec![0x10, 0x20, 0x30, 0x40],
        ];
        for frame in &frames {
            hub.send_to_browser("sess1", frame.clone()).unwrap();
        }
        for expected in &frames {
            let received = rx.try_recv().expect("should receive frame");
            assert_eq!(&received, expected);
        }
    }

    #[test]
    fn relay_browser_to_client_forwarded() {
        let hub = test_hub();
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let frame = vec![0xDE, 0xAD, 0xBE, 0xEF];
        hub.send_to_client("dev1", "key1", frame.clone()).unwrap();
        let received = client_rx.try_recv().expect("client should receive frame");
        assert_eq!(received, OutFrame::Binary(frame));
    }

    #[test]
    fn relay_to_unknown_session_returns_err() {
        let hub = test_hub();
        let result = hub.send_to_browser_conn("nonexistent-session", "conn-x", vec![1, 2, 3]);
        assert!(
            result.is_err(),
            "send_to_browser_conn on unknown session should return Err"
        );
    }

    #[test]
    fn relay_to_unknown_client_returns_err() {
        let hub = test_hub();
        let result = hub.send_to_client("nonexistent-device", "key1", vec![1, 2, 3]);
        assert!(
            result.is_err(),
            "send_to_client on unknown device should return Err"
        );
    }

    #[test]
    fn multiple_browsers_same_session_all_receive() {
        let hub = test_hub();
        let (_conn1, mut rx1) = hub.register_browser("sess1");
        let (_conn2, mut rx2) = hub.register_browser("sess1");
        let frame = vec![0x55, 0x66, 0x77];
        hub.send_to_browser("sess1", frame.clone()).unwrap();
        let r1 = rx1.try_recv().expect("browser 1 should receive");
        let r2 = rx2.try_recv().expect("browser 2 should receive");
        assert_eq!(r1, frame);
        assert_eq!(r2, frame);
    }

    #[test]
    fn targeted_browser_send_only_reaches_target() {
        let hub = test_hub();
        let (conn1, mut rx1) = hub.register_browser("sess1");
        let (_conn2, mut rx2) = hub.register_browser("sess1");
        let frame = vec![0xAB, 0xCD];
        hub.send_to_browser_conn("sess1", &conn1, frame.clone())
            .unwrap();
        assert_eq!(
            rx1.try_recv()
                .expect("browser 1 should receive targeted send"),
            frame
        );
        assert!(
            rx2.try_recv().is_err(),
            "browser 2 should not receive targeted send to browser 1"
        );
    }

    #[test]
    fn unregister_browser_reduces_recipients() {
        let hub = test_hub();
        let (conn1, _rx1) = hub.register_browser("sess1");
        let (_conn2, mut rx2) = hub.register_browser("sess1");
        // Unregister browser 1
        hub.unregister_browser("sess1", &conn1);
        let frame = vec![0x11, 0x22, 0x33];
        hub.send_to_browser("sess1", frame.clone()).unwrap();
        // Browser 2 should still receive
        let received = rx2
            .try_recv()
            .expect("remaining browser should receive after unregister");
        assert_eq!(received, frame);
    }

    #[test]
    fn client_fallback_to_first_key() {
        let hub = test_hub();
        let mut rx_a = hub.register_client("dev1", "key-a", "127.0.0.1", "2.0.0", "linux");
        let mut rx_b = hub.register_client("dev1", "key-b", "127.0.0.1", "2.0.0", "linux");
        let frame = vec![0xF0, 0x0F];
        // Empty client_key triggers fallback to first available client
        hub.send_to_client("dev1", "", frame.clone()).unwrap();
        // Exactly one of them should receive the frame
        let got_a = rx_a.try_recv().ok();
        let got_b = rx_b.try_recv().ok();
        let total = got_a.is_some() as u32 + got_b.is_some() as u32;
        assert_eq!(
            total, 1,
            "exactly one client should receive when using fallback empty key"
        );
        if let Some(f) = got_a {
            assert_eq!(f, OutFrame::Binary(frame.clone()));
        }
        if let Some(f) = got_b {
            assert_eq!(f, OutFrame::Binary(frame));
        }
    }

    #[test]
    fn broadcast_to_browsers_for_user_is_scoped() {
        let hub = test_hub();
        let (_a, mut rx_a) = hub.register_browser_as_user("sess-a", "user-a");
        let (_b, mut rx_b) = hub.register_browser_as_user("sess-b", "user-b");
        let frame = vec![7, 8, 9];

        hub.broadcast_to_browsers_for_user("user-a", frame.clone());

        assert_eq!(rx_a.try_recv().unwrap(), frame);
        assert!(
            rx_b.try_recv().is_err(),
            "user-b browser must not receive user-a broadcast"
        );
    }

    /// `is_client_connected` gate: if the device is gone, browser input must
    /// not be silently dropped — the hub must report "not connected" so the
    /// caller can surface a status=offline frame to the browser.
    #[test]
    fn browser_input_is_gated_by_client_connection() {
        let hub = test_hub();
        hub.set_session_route("sess1", "dev-ghost", "key1");
        // No client registered for `dev-ghost` → `is_client_connected` is false.
        assert!(!hub.is_client_connected("dev-ghost"));

        // After the client connects, the gate opens.
        hub.register_client("dev-ghost", "key1", "127.0.0.1", "3.13.1", "linux");
        assert!(hub.is_client_connected("dev-ghost"));
    }
    #[test]
    fn issue11_broadcast_payload_is_shared_and_draining_returns_byte_budget() {
        let hub = test_hub();
        let (conn, mut a) = hub.register_browser("budget");
        let (_, mut b) = hub.register_browser("budget");
        hub.send_to_browser("budget", vec![1; 1024 * 1024]).unwrap();
        let a_frame = a.try_recv().unwrap();
        let b_frame = b.try_recv().unwrap();
        assert_eq!(a_frame.as_ptr(), b_frame.as_ptr());
        for _ in 0..32 {
            hub.send_to_browser_conn("budget", &conn, vec![2; 1024 * 1024])
                .unwrap();
            assert_eq!(a.try_recv().unwrap().len(), 1024 * 1024);
        }
    }

    #[tokio::test]
    async fn issue11_all_browser_delivery_paths_close_on_byte_overflow() {
        for path in 0..3 {
            let hub = test_hub();
            let (conn, mut rx) = hub.register_browser_as_user("budget", "u");
            for _ in 0..=BROWSER_QUEUE_BYTES / (1024 * 1024) {
                let bytes = vec![1; 1024 * 1024];
                match path {
                    0 => {
                        hub.send_to_browser("budget", bytes).unwrap();
                    }
                    1 => {
                        let _ = hub.send_to_browser_conn("budget", &conn, bytes);
                    }
                    _ => hub.broadcast_to_browsers_for_user("u", bytes),
                }
            }
            assert!(
                !hub.inner
                    .read()
                    .unwrap()
                    .browsers
                    .get("budget")
                    .is_some_and(|m| m.contains_key(&conn))
            );
            assert!(
                rx.recv().await.is_none(),
                "overflow must discard queued frames and close for recovery"
            );
        }
    }
}
