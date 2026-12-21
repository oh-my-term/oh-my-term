//! RelayHub core: omtc client registry, pending signed-rename/authorize-pubkey
//! round-trip tables, connect/disconnect callbacks, session routes, and the
//! observer-metric helpers shared by the browser send paths.

use super::*;

/// Epoch carried by a frame whose transport identity is UNRESOLVED — the
/// legacy/test entry point (`handle_client_message`) derives it as "whatever
/// the registry currently holds" and falls back to this sentinel when the
/// registry holds nothing. The epoch guards accept it ONLY against an empty
/// registry entry: a real transport always carries its claimed
/// `device_connections.conn_epoch` (>= 1).
pub(crate) const UNBOUND_CONN_EPOCH: i64 = i64::MIN;

impl RelayHub {
    pub fn new() -> Self {
        RelayHub {
            device_relay: crate::device_relay::DeviceRelay::default(),
            inner: RwLock::new(HubInner::new()),
            relay_node_id: 0,
            on_client_connect: RwLock::new(None),
            on_client_disconnect: RwLock::new(None),
            stun_public_addr: std::sync::OnceLock::new(),
            pending_rename: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_rename_request_id: std::sync::atomic::AtomicU64::new(1),
            pending_session_rename: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_session_rename_request_id: std::sync::atomic::AtomicU64::new(1),
            pending_authorize_pubkey: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_authorize_pubkey_request_id: std::sync::atomic::AtomicU64::new(1),
            file_gate: crate::file_relay::FileRelayGate::new(),
            self_weak: std::sync::OnceLock::new(),
            #[cfg(test)]
            reconcile_fail_reads: std::sync::Mutex::new([false; 2]),
        }
    }

    /// Tests only: from now on, make a reconcile frame's session-list read
    /// before storage fail (`before`), the one after it (`after`), or
    /// both — until called again with both off.
    #[cfg(test)]
    pub(super) fn fail_reconcile_reads(&self, before: bool, after: bool) {
        *self.reconcile_fail_reads.lock().unwrap() = [before, after];
    }

    /// Production constructor: records the Arc so throttled file-transfer
    /// forwards can resume from their spawned task.
    #[cfg(test)]
    pub fn new_arc() -> Arc<Self> {
        Self::new_arc_for_node(0)
    }

    pub fn new_arc_for_node(relay_node_id: u16) -> Arc<Self> {
        let me = Arc::new(Self { relay_node_id, ..Self::new() });
        let _ = me.self_weak.set(Arc::downgrade(&me));
        me
    }

    pub(super) fn hub_arc(&self) -> Option<Arc<RelayHub>> {
        self.self_weak.get().and_then(std::sync::Weak::upgrade)
    }

    pub(super) fn detach_browser_conn_locked(
        inner: &mut HubInner,
        session_id: &str,
        conn_id: &str,
    ) -> bool {
        let mut detached_channel_id = None;
        if let Some(session_map) = inner.browsers.get_mut(session_id) {
            if let Some(entry) = session_map.remove(conn_id) {
                detached_channel_id = entry.channel_id;
            }
            if session_map.is_empty() {
                inner.browsers.remove(session_id);
            }
        }
        if let Some(channel_id) = detached_channel_id {
            if let Some(channel_map) = inner.observer_channels.get_mut(session_id) {
                if let Some(channel) = channel_map.get_mut(&channel_id) {
                    if channel.conn_id.as_deref() == Some(conn_id) {
                        channel.conn_id = None;
                        channel.expires_at = Some(Instant::now() + OBSERVER_RECOVERY_WINDOW);
                    }
                }
            }
            return true;
        }
        false
    }

    pub(super) fn refresh_observer_metrics_locked(inner: &HubInner, _session_id: &str) {
        // release#2: the observer gauges carry no session/device label, so
        // this is a server-wide sum — refreshing just the triggering
        // session would leave whichever session wrote last overwriting
        // all the others.
        let mut live_channels = 0usize;
        let mut frames = 0usize;
        let mut bytes = 0usize;
        let mut seen: std::collections::HashSet<&String> = std::collections::HashSet::new();
        for sid in inner
            .observer_streams
            .keys()
            .chain(inner.observer_channels.keys())
        {
            if !seen.insert(sid) {
                continue;
            }
            if let Some(stream) = inner.observer_streams.get(sid) {
                frames += stream.frames.len();
                bytes += stream.total_bytes;
            }
            if let Some(channel_map) = inner.observer_channels.get(sid) {
                live_channels += channel_map
                    .values()
                    .filter(|channel| channel.conn_id.is_some())
                    .count();
            }
        }
        metrics::set_session_state(live_channels, frames, bytes);
    }

    // -----------------------------------------------------------------------
    // Pending signed-rename round-trip table (Sprint 2 B4)
    // -----------------------------------------------------------------------

    pub fn next_rename_request_id(&self) -> u64 {
        self.next_rename_request_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn register_pending_rename(
        &self,
        request_id: u64,
        device_id: &str,
        client_key: &str,
    ) -> tokio::sync::oneshot::Receiver<omt_common::proto::v3::DeviceRenameAckBody> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending_rename.lock().unwrap().insert(
            request_id,
            PendingDeviceRename {
                device_id: device_id.to_string(),
                client_key: client_key.to_string(),
                tx,
            },
        );
        rx
    }

    /// Resolve a pending waiter with an ack. Returns true if a waiter was present.
    pub fn resolve_pending_rename(
        &self,
        device_id: &str,
        client_key: &str,
        request_id: u64,
        body: omt_common::proto::v3::DeviceRenameAckBody,
    ) -> bool {
        let mut pending = self.pending_rename.lock().unwrap();
        let Some(entry) = pending.get(&request_id) else {
            return false;
        };
        if entry.device_id != device_id || entry.client_key != client_key {
            return false;
        }
        let Some(entry) = pending.remove(&request_id) else {
            return false;
        };
        let _ = entry.tx.send(body);
        true
    }

    /// Drop any waiter for this request_id without sending. Used on timeout so
    /// a late ack doesn't linger in the table.
    pub fn drop_pending_rename(&self, request_id: u64) {
        let _ = self.pending_rename.lock().unwrap().remove(&request_id);
    }

    pub fn next_session_rename_request_id(&self) -> u64 {
        self.next_session_rename_request_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn register_pending_session_rename(
        &self,
        request_id: u64,
        device_id: &str,
        client_key: &str,
    ) -> tokio::sync::oneshot::Receiver<omt_common::proto::v3::SessionRenameAckBody> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending_session_rename.lock().unwrap().insert(
            request_id,
            PendingSessionRename {
                device_id: device_id.to_string(),
                client_key: client_key.to_string(),
                tx,
            },
        );
        rx
    }

    pub fn resolve_pending_session_rename(
        &self,
        device_id: &str,
        client_key: &str,
        request_id: u64,
        body: omt_common::proto::v3::SessionRenameAckBody,
    ) -> bool {
        let mut pending = self.pending_session_rename.lock().unwrap();
        let Some(entry) = pending.get(&request_id) else {
            return false;
        };
        if entry.device_id != device_id || entry.client_key != client_key {
            return false;
        }
        let Some(entry) = pending.remove(&request_id) else {
            return false;
        };
        let _ = entry.tx.send(body);
        true
    }

    pub fn drop_pending_session_rename(&self, request_id: u64) {
        let _ = self
            .pending_session_rename
            .lock()
            .unwrap()
            .remove(&request_id);
    }

    pub fn next_authorize_pubkey_request_id(&self) -> u64 {
        self.next_authorize_pubkey_request_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn register_pending_authorize_pubkey(
        &self,
        request_id: u64,
        device_id: &str,
        client_key: &str,
    ) -> tokio::sync::oneshot::Receiver<omt_common::proto::v3::AuthorizePubkeyAckBody> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending_authorize_pubkey.lock().unwrap().insert(
            request_id,
            PendingAuthorizePubkey {
                device_id: device_id.to_string(),
                client_key: client_key.to_string(),
                tx,
            },
        );
        rx
    }

    pub fn resolve_pending_authorize_pubkey(
        &self,
        device_id: &str,
        client_key: &str,
        request_id: u64,
        body: omt_common::proto::v3::AuthorizePubkeyAckBody,
    ) -> bool {
        let mut pending = self.pending_authorize_pubkey.lock().unwrap();
        let Some(entry) = pending.get(&request_id) else {
            return false;
        };
        if entry.device_id != device_id || entry.client_key != client_key {
            return false;
        }
        if let Some(entry) = pending.remove(&request_id) {
            let _ = entry.tx.send(body);
            true
        } else {
            false
        }
    }

    pub fn drop_pending_authorize_pubkey(&self, request_id: u64) {
        let _ = self
            .pending_authorize_pubkey
            .lock()
            .unwrap()
            .remove(&request_id);
    }

    /// Return the `client_key` of an online omtc for this device. None if offline.
    pub fn client_key_for_device(&self, device_id: &str) -> Option<String> {
        let inner = self.inner.read().unwrap();
        inner.clients.get(device_id)?.keys().next().cloned()
    }

    pub fn protocol_for_device(&self, device_id: &str) -> Option<String> {
        let inner = self.inner.read().unwrap();
        let client = inner.clients.get(device_id)?.values().next()?;
        Some(client.protocol_version.clone())
    }

    // -----------------------------------------------------------------------
    // Callback setters
    // -----------------------------------------------------------------------

    pub fn set_on_client_connect(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        let mut guard = self.on_client_connect.write().unwrap();
        *guard = Some(Arc::new(f));
    }

    pub fn set_on_client_disconnect(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        let mut guard = self.on_client_disconnect.write().unwrap();
        *guard = Some(Arc::new(f));
    }

    pub(super) fn fire_connect(&self, device_id: &str) {
        if let Ok(guard) = self.on_client_connect.read() {
            if let Some(ref cb) = *guard {
                cb(device_id);
            }
        }
    }

    pub(super) fn fire_disconnect(&self, device_id: &str) {
        if let Ok(guard) = self.on_client_disconnect.read() {
            if let Some(ref cb) = *guard {
                cb(device_id);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Client management
    // -----------------------------------------------------------------------

    /// Register a new client. Returns the receiver the write pump will drain.
    /// If a client with the same device_id+client_key already exists, the old
    /// sender is dropped (which closes the old write pump's channel).
    pub fn register_client(
        &self,
        device_id: &str,
        client_key: &str,
        remote_addr: &str,
        client_version: &str,
        client_os: &str,
    ) -> mpsc::Receiver<OutFrame> {
        self.register_client_with_protocol(
            device_id,
            client_key,
            remote_addr,
            client_version,
            client_os,
            "",
        )
        .0
    }

    /// Register a new client. Returns the receiver the write pump will drain
    /// plus whether this registration comes from the same daemon process as
    /// the device's previous registration (client_key is the omtc pid from
    /// the handshake URL). Used by the `device_reconnected` broadcast to let
    /// browsers keep their WebSocket across a same-process device-leg blip.
    ///
    /// `same_process` requires both keys to parse as a numeric pid: the
    /// "default" placeholder (pid param absent) never qualifies.
    pub fn register_client_with_protocol(
        &self,
        device_id: &str,
        client_key: &str,
        remote_addr: &str,
        client_version: &str,
        client_os: &str,
        protocol_version: &str,
    ) -> (mpsc::Receiver<OutFrame>, bool) {
        let (rx, _tx, same_process) = self.register_client_owned(
            device_id,
            client_key,
            remote_addr,
            client_version,
            client_os,
            protocol_version,
        );
        (rx, same_process)
    }

    /// Like `register_client_with_protocol`, but also returns a clone of
    /// the sender inserted for THIS registration (codex round 6): the
    /// connection's own outbound transport, captured before any other
    /// task can observe or replace the map entry. The read pump threads it
    /// through as proven connection identity — reply pinning (the P2P
    /// lease_ok) must never fall back to a map lookup, which answers with
    /// the CURRENT entry, not the asking connection's.
    pub fn register_client_owned(
        &self,
        device_id: &str,
        client_key: &str,
        remote_addr: &str,
        client_version: &str,
        client_os: &str,
        protocol_version: &str,
    ) -> (mpsc::Receiver<OutFrame>, mpsc::Sender<OutFrame>, bool) {
        let (tx, rx) = mpsc::channel::<OutFrame>(64);
        let entry = ClientEntry {
            tx: tx.clone(),
            remote_addr: remote_addr.to_string(),
            client_version: client_version.to_string(),
            client_os: client_os.to_string(),
            protocol_version: protocol_version.to_string(),
            conn_epoch: 0,
        };
        let mut inner = self.inner.write().unwrap();
        // Compare before updating: same pid reconnecting after a WS blip means
        // the E2E session keys in the daemon's memory are still intact.
        let same_process = matches!(&inner.last_device_pid.get(device_id), Some(prev)
            if *prev == client_key && client_key.parse::<u64>().is_ok());
        inner
            .last_device_pid
            .insert(device_id.to_string(), client_key.to_string());
        let device_map = inner.clients.entry(device_id.to_string()).or_default();
        // Replacing drops the old Sender, closing that channel. A re-register
        // is a NEW transport iteration: omtc tears every P2P attempt down
        // (`p2p.reset()` in connect_once, which sends no STATE), so the
        // direct channels of this deployment's sessions died with it — even
        // when the key (a pid) and route are unchanged. Demote NOW or the
        // relay broadcast stays filtered until the 90 s stale sweep (#208
        // mobile freeze, device-restart shape the unregister path misses
        // because #22 refuses the OLD channel's late unregister).
        let replaced = device_map.contains_key(client_key);
        device_map.insert(client_key.to_string(), entry);
        if replaced {
            let stale: Vec<String> = inner
                .session_routes
                .iter()
                .filter(|(_, route)| route.device_id == device_id && route.client_key == client_key)
                .map(|(sid, _)| sid.clone())
                .collect();
            let mut demoted = false;
            for sid in &stale {
                demoted |= Self::demote_session_viewers_locked(&mut inner, sid, "device_replaced");
            }
            if demoted {
                Self::refresh_p2p_active_gauge_locked(&inner);
            }
        }
        (rx, tx, same_process)
    }

    /// Remove ONE (device, key) entry together with the routes and activity
    /// memos it owned. Every entry-removal path funnels through here: a gone
    /// transport no longer owns anything, and a memo left behind is judged
    /// legacy by the idle sweep (its exempting client entry is gone) and
    /// publishes a spurious idle for a session this node no longer owns.
    /// Observer streams and files_cwd are deliberately kept for the
    /// reconnect/resume path; the claim rebuilds routes.
    fn remove_client_entry_locked(
        inner: &mut HubInner,
        device_id: &str,
        client_key: &str,
    ) -> Option<ClientEntry> {
        let entry = inner
            .clients
            .get_mut(device_id)
            .and_then(|device_map| device_map.remove(client_key));
        if let Some(device_map) = inner.clients.get(device_id) {
            if device_map.is_empty() {
                inner.clients.remove(device_id);
            }
        }
        let stale: Vec<String> = inner
            .session_routes
            .iter()
            .filter(|(_, route)| route.device_id == device_id && route.client_key == client_key)
            .map(|(sid, _)| sid.clone())
            .collect();
        // #208 mobile freeze (2026-11-22): the device leg dying means every
        // direct channel of its sessions died with it — omtc's p2p.reset()
        // sends no STATE (the outgoing path is the thing being reset), so
        // omts would keep filtering the relayed kv>0 copies for this viewer
        // until the 90 s stale sweep (the viewer's 30 s stall detector then
        // recycles the WS, which is the "frozen for tens of seconds" field
        // report). Demote NOW so the relay broadcast reopens on the next
        // frame; the viewer renegotiates after its own WS settles. No revoke
        // and no session deletion: the device is gone, but the viewer and
        // its (now stale) channel state are still meaningful for cleanup.
        let mut demoted = false;
        for sid in &stale {
            demoted |= Self::demote_session_viewers_locked(inner, sid, "device_lost");
        }
        if demoted {
            Self::refresh_p2p_active_gauge_locked(inner);
        }
        for sid in stale {
            inner.session_routes.remove(&sid);
            inner.session_activity.remove(&sid);
        }
        entry
    }

    pub fn unregister_client(&self, device_id: &str, client_key: &str) {
        let mut inner = self.inner.write().unwrap();
        Self::remove_client_entry_locked(&mut inner, device_id, client_key);
    }

    /// [`Self::unregister_client`] gated on the entry still being THIS
    /// registration (gitea#22): the channel identity is the registration
    /// identity. `my_tx` is the caller's handle — typically a
    /// `WeakSender::upgrade()` result from a read pump tearing down: the
    /// upgrade succeeds exactly while the hub's map entry is still the
    /// registration that channel belongs to (a same-key replacement drops the
    /// old Sender, making the upgrade fail). A mismatched or absent handle is
    /// a no-op: the entry belongs to a newer registration whose own teardown
    /// (or the removal path that dropped it) owns the cleanup.
    pub fn unregister_client_if_sender_current(
        &self,
        device_id: &str,
        client_key: &str,
        my_tx: Option<&mpsc::Sender<OutFrame>>,
    ) -> bool {
        let Some(my_tx) = my_tx else {
            return false;
        };
        let mut inner = self.inner.write().unwrap();
        let is_current = inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.tx.same_channel(my_tx))
            .unwrap_or(false);
        if !is_current {
            return false;
        }
        Self::remove_client_entry_locked(&mut inner, device_id, client_key);
        true
    }

    /// [`Self::set_client_conn_epoch`] gated on the entry still being THIS
    /// registration: the claim `.await`s, and a same-key re-registration in
    /// that window would otherwise have the OLD connection stamp ITS epoch
    /// onto the NEW entry (cross-write, gitea#22).
    pub fn set_client_conn_epoch_if_sender_current(
        &self,
        device_id: &str,
        client_key: &str,
        my_tx: &mpsc::Sender<OutFrame>,
        conn_epoch: i64,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        let is_current = inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.tx.same_channel(my_tx))
            .unwrap_or(false);
        if !is_current {
            return false;
        }
        if let Some(entry) = inner
            .clients
            .get_mut(device_id)
            .and_then(|device_map| device_map.get_mut(client_key))
        {
            entry.conn_epoch = conn_epoch;
        }
        true
    }

    /// Record the `device_connections.conn_epoch` this transport claimed at
    /// connect, so the heartbeat tick can compare it against the DB (a
    /// mismatch or a missing DB row = replaced elsewhere = evict).
    pub fn set_client_conn_epoch(&self, device_id: &str, client_key: &str, conn_epoch: i64) {
        let mut inner = self.inner.write().unwrap();
        if let Some(entry) = inner
            .clients
            .get_mut(device_id)
            .and_then(|device_map| device_map.get_mut(client_key))
        {
            entry.conn_epoch = conn_epoch;
        }
    }

    /// The claimed epoch of ONE local transport (None = not registered).
    /// Reconcile handlers use this for the pre-write epoch guard.
    pub fn client_conn_epoch(&self, device_id: &str, client_key: &str) -> Option<i64> {
        let inner = self.inner.read().unwrap();
        inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.conn_epoch)
    }

    /// True when `conn_epoch` is still the registration this hub holds for
    /// (device_id, client_key) — i.e. the frame's transport has not been
    /// replaced by a newer claim of the same key. The stateful status
    /// handlers use this BEFORE any write (DB status, route removal, P2P
    /// clear), not just before a route insert.
    ///
    /// Strict by construction: a frame must name EXACTLY what the registry
    /// holds. `None` and `Some(0)` are "no comparable registration" shapes,
    /// and only match the epoch that means the same thing:
    /// - `None`: nothing registered for the key. Only the legacy/test entry
    ///   point (`handle_client_message` passing `UNBOUND_CONN_EPOCH`) has no
    ///   identity to check; a real transport whose registration is already
    ///   gone is stale.
    /// - `Some(0)`: a registration replaced in the pre-claim window
    ///   (register_client_owned resets to 0 before the async DB claim lands).
    ///   Only a frame that itself claims epoch 0 passes — the same verdict
    ///   `repin_session_route_if_current` reaches, so the pre-check can never
    ///   be weaker than the atomic gate below it.
    pub fn transport_epoch_is_current(
        &self,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
    ) -> bool {
        let inner = self.inner.read().unwrap();
        Self::transport_epoch_is_current_locked(&inner, device_id, client_key, conn_epoch)
    }

    /// [`Self::transport_epoch_is_current`] for callers that already hold a
    /// hub lock and must stay atomic with their write.
    pub(super) fn transport_epoch_is_current_locked(
        inner: &HubInner,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
    ) -> bool {
        match inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.conn_epoch)
        {
            None => conn_epoch == UNBOUND_CONN_EPOCH,
            Some(0) => conn_epoch == 0,
            Some(current) => current == conn_epoch,
        }
    }

    /// Local transports with their claimed epochs:
    /// (device_id, client_key, conn_epoch). Entries still at epoch 0 (the
    /// pre-claim window) are skipped — they are brand new, not zombies.
    /// Snapshot for the heartbeat's epoch self-check, carrying each
    /// transport's WEAK channel handle so the eviction after the DB `.await`
    /// can verify it still targets the registration the snapshot saw
    /// (gitea#22: a same-key re-registration in the await window would
    /// otherwise be the entry the mismatch evicts — the NEW transport).
    pub fn client_epoch_snapshot(&self) -> Vec<(String, String, i64, mpsc::WeakSender<OutFrame>)> {
        self.client_registration_snapshot()
            .into_iter()
            .filter(|(_, _, epoch, _)| *epoch != 0)
            .collect()
    }

    pub fn client_registration_snapshot(
        &self,
    ) -> Vec<(String, String, i64, mpsc::WeakSender<OutFrame>)> {
        let inner = self.inner.read().unwrap();
        inner
            .clients
            .iter()
            .flat_map(|(device_id, device_map)| {
                device_map.iter().map(|(client_key, entry)| {
                    (
                        device_id.clone(),
                        client_key.clone(),
                        entry.conn_epoch,
                        entry.tx.downgrade(),
                    )
                })
            })
            .collect()
    }

    /// An authorization lookup awaited outside the hub lock. A replacement
    /// registered in that interval must be judged by its own next lookup.
    pub fn disconnect_client_if_current(
        &self,
        device_id: &str,
        client_key: &str,
        snapshot_tx: &mpsc::Sender<OutFrame>,
    ) {
        let mut inner = self.inner.write().unwrap();
        if inner
            .clients
            .get(device_id)
            .and_then(|keys| keys.get(client_key))
            .is_some_and(|entry| entry.tx.same_channel(snapshot_tx))
        {
            Self::remove_client_entry_locked(&mut inner, device_id, client_key);
        }
    }

    /// Evict ONE stale transport (heartbeat epoch self-check): send the
    /// handoff frame so the PTY holder stops feeding THIS transport before
    /// the close lands (P1-2 — without it a cross-node takeover has a
    /// one-tick dual-reader window on the holder), then close with the
    /// takeover-evicted code so omtc exits its relay loop instead of
    /// reconnecting into a ping-pong.
    pub fn evict_stale_client(
        &self,
        device_id: &str,
        client_key: &str,
        snapshot_tx: Option<&mpsc::Sender<OutFrame>>,
    ) {
        let mut inner = self.inner.write().unwrap();
        // Sender-gated (gitea#22): the caller snapshot happened before an
        // `.await`; a same-key re-registration in that window must not be
        // evicted by the OLD snapshot's mismatch — the entry it would remove
        // belongs to the NEW transport.
        if let Some(snapshot_tx) = snapshot_tx {
            let is_current = inner
                .clients
                .get(device_id)
                .and_then(|device_map| device_map.get(client_key))
                .map(|entry| entry.tx.same_channel(snapshot_tx))
                .unwrap_or(false);
            if !is_current {
                tracing::debug!(
                    "stale-epoch eviction of {}:{} stood down: registration replaced since the snapshot",
                    device_id,
                    client_key
                );
                return;
            }
        }
        // remove_client_entry_locked also drops the routes/memos this key
        // owned: the evicted pump's own teardown no longer cleans them (its
        // sender-gated unregister is a no-op once the entry is gone here),
        // and a memo left behind reads as legacy to the idle sweep.
        let Some(entry) = Self::remove_client_entry_locked(&mut inner, device_id, client_key)
        else {
            return;
        };
        drop(inner);
        let handoff_frame = encode_server_msg(&TerminalMessage {
            msg_type: "handoff".to_string(),
            device_id: device_id.to_string(),
            ..Default::default()
        });
        if !handoff_frame.is_empty() {
            let _ = entry.tx.try_send(OutFrame::Binary(handoff_frame));
        }
        let _ = entry.tx.try_send(OutFrame::Close {
            code: CLOSE_TAKEOVER_EVICTED,
            reason: "stale_epoch".into(),
        });
        // Dropping `entry` closes the channel after the queued frames.
    }

    pub fn has_client_connected(&self, device_id: &str) -> bool {
        let inner = self.inner.read().unwrap();
        inner
            .clients
            .get(device_id)
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    pub fn is_client_connected(&self, device_id: &str) -> bool {
        self.has_client_connected(device_id)
    }

    /// Remove ALL legacy `/ws/client` connections for a device without
    /// touching any active `/ws/device-relay` session (used during
    /// `catalog-handoff` migration).
    pub fn disconnect_legacy_client(&self, device_id: &str) {
        let mut inner = self.inner.write().unwrap();
        let keys: Vec<String> = inner
            .clients
            .get(device_id)
            .map(|device_map| device_map.keys().cloned().collect())
            .unwrap_or_default();
        for key in keys {
            Self::remove_client_entry_locked(&mut inner, device_id, &key);
        }
    }

    /// Remove ALL clients for a device (legacy `/ws/client` and
    /// `/ws/device-relay`, e.g. revoke, delete, admin force-disconnect).
    pub fn disconnect_client(&self, device_id: &str) {
        self.disconnect_legacy_client(device_id);
        self.device_relay.disconnect(device_id);
    }

    /// Remove ALL clients for a device after pushing an explicit WebSocket
    /// close frame through each write pump. Used by the takeover timeout
    /// path to signal eviction with a specific close code — the client
    /// inspects the code to tell "you were evicted" (exit) from "network
    /// error" (reconnect). Route/memo cleanup as `disconnect_client`.
    ///
    /// Note: `try_send` may fail if the channel is full (write pump stuck);
    /// in that case we log and still drop the entry, so a wedged client is
    /// removed from the hub regardless.
    pub(crate) fn disconnect_client_with_close(&self, device_id: &str, code: u16, reason: &str) {
        let mut inner = self.inner.write().unwrap();
        let keys: Vec<String> = inner
            .clients
            .get(device_id)
            .map(|device_map| device_map.keys().cloned().collect())
            .unwrap_or_default();
        for key in keys {
            let Some(entry) = Self::remove_client_entry_locked(&mut inner, device_id, &key) else {
                continue;
            };
            let frame = OutFrame::Close {
                code,
                reason: reason.to_string(),
            };
            if let Err(e) = entry.tx.try_send(frame) {
                tracing::warn!(
                    "disconnect_client_with_close: failed to enqueue close for {}:{} (code={}, reason={:?}): {}",
                    device_id,
                    key,
                    code,
                    reason,
                    e,
                );
            }
            // Dropping `entry` (which owns `tx`) closes the channel —
            // but any already-queued items (the close frame above) are
            // still delivered to the receiver before it sees the
            // channel-closed sentinel.
        }
    }

    pub fn connected_device_ids(&self) -> Vec<String> {
        let inner = self.inner.read().unwrap();
        inner.clients.keys().cloned().collect()
    }

    pub fn connected_client_keys(&self) -> Vec<(String, String)> {
        let inner = self.inner.read().unwrap();
        let mut clients = Vec::new();
        for (device_id, entries) in &inner.clients {
            clients.extend(entries.keys().map(|key| (device_id.clone(), key.clone())));
        }
        clients
    }

    pub fn connected_client_count(&self) -> usize {
        let inner = self.inner.read().unwrap();
        inner.clients.values().map(HashMap::len).sum()
    }

    pub fn clients_for_device(&self, device_id: &str) -> Vec<ClientInfo> {
        let inner = self.inner.read().unwrap();
        let Some(clients) = inner.clients.get(device_id) else {
            return Vec::new();
        };
        clients
            .iter()
            .map(|(key, entry)| ClientInfo {
                device_id: device_id.to_owned(),
                client_key: key.clone(),
                remote_addr: entry.remote_addr.clone(),
                client_version: entry.client_version.clone(),
                client_os: entry.client_os.clone(),
                protocol_version: entry.protocol_version.clone(),
            })
            .collect()
    }

    // -----------------------------------------------------------------------
    // Session routing
    // -----------------------------------------------------------------------

    pub fn set_session_route(&self, session_id: &str, device_id: &str, client_key: &str) {
        let mut inner = self.inner.write().unwrap();
        Self::pin_route_locked(&mut inner, session_id, device_id, client_key);
    }

    /// Last-page frozen view (feature train 2026-10): install a route for
    /// a DEAD row (exited/lost/error) — the browser→client choke point
    /// then refuses everything except the cached-page refresh.
    pub fn set_session_route_frozen(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        frozen: bool,
    ) {
        let mut inner = self.inner.write().unwrap();
        Self::install_route_locked(&mut inner, session_id, device_id, client_key, frozen);
    }

    /// Whether the sid's route is a frozen (dead-row) route.
    pub fn route_is_frozen(&self, session_id: &str) -> bool {
        self.inner
            .read()
            .unwrap()
            .session_routes
            .get(session_id)
            .map(|r| r.frozen)
            .unwrap_or(false)
    }

    /// Connection-setup twin of the repin family (gitea#22): pin the route
    /// AND seed the activity memo for one reclaimed session, but only while
    /// the hub entry is still THIS registration (`my_tx` is the channel
    /// handle captured at registration). The list query that produced the
    /// reclaim plan `.await`s — a same-key re-registration in that window
    /// would otherwise have the OLD transport's loop overwrite the new
    /// transport's routes (and re-seed stale durable activity over the fresh
    /// replay). One write lock covers check + route + seed, so nothing slips
    /// between them. Returns true when the route was written.
    pub fn rebuild_session_route_if_sender_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        my_tx: &mpsc::Sender<OutFrame>,
        activity_active: bool,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        let is_current = inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.tx.same_channel(my_tx))
            .unwrap_or(false);
        if !is_current {
            return false;
        }
        Self::pin_route_locked(&mut inner, session_id, device_id, client_key);
        Self::seed_session_activity_locked(&mut inner, session_id, activity_active);
        true
    }

    /// Frame-path repin gated on channel identity instead of epoch
    /// (gitea#22): the DB `conn_epoch` is NOT a registration identity — the
    /// row is deleted on disconnect and a fresh claim re-numbers from 1, so
    /// a stale frame can match a successor's epoch after a full
    /// disconnect→reconnect cycle. The upgraded `conn_tx` a dispatch already
    /// carries IS unique to one registration (a same-key replacement drops
    /// the old Sender), and the check shares one write lock with the route
    /// write. Returns true when the route was written.
    pub fn repin_session_route_if_sender_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_tx: &mpsc::Sender<OutFrame>,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        let is_current = inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.tx.same_channel(conn_tx))
            .unwrap_or(false);
        if !is_current {
            return false;
        }
        Self::pin_route_locked(&mut inner, session_id, device_id, client_key);
        true
    }

    /// Re-pin the session route to the ARRIVING transport, but only while
    /// that transport is still locally registered AT `conn_epoch`. The epoch
    /// check and the route write share one write lock, so a concurrent
    /// unregister+reconnect cannot slip a stale frame's route in between the
    /// two — such a route would point at an already-removed transport and
    /// the P2P grant query would defer again until the next status frame.
    /// Returns true when the route was written.
    pub fn repin_session_route_if_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        let current = inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.conn_epoch);
        if current != Some(conn_epoch) {
            return false;
        }
        Self::pin_route_locked(&mut inner, session_id, device_id, client_key);
        true
    }

    fn pin_route_locked(inner: &mut HubInner, session_id: &str, device_id: &str, client_key: &str) {
        Self::install_route_locked(inner, session_id, device_id, client_key, false);
    }

    /// Install a route, demoting the session's viewers first when the route
    /// moves to a different transport. Every route writer funnels through
    /// here: the device leg that carried the old channels is gone (a
    /// different key is a restarted/replaced omtc; its reset sends no
    /// STATE), and a route installed during a DB query window must not
    /// reopen the relay filter the demote just closed. Same-transport
    /// re-pins keep their channels.
    fn install_route_locked(
        inner: &mut HubInner,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        frozen: bool,
    ) {
        let replaced = inner.session_routes.get(session_id).is_some_and(|prev| {
            prev.device_id != device_id || prev.client_key != client_key
        });
        if replaced
            && Self::demote_session_viewers_locked(inner, session_id, "device_replaced")
        {
            Self::refresh_p2p_active_gauge_locked(inner);
        }
        inner.session_routes.insert(
            session_id.to_string(),
            SessionRoute {
                device_id: device_id.to_string(),
                client_key: client_key.to_string(),
                frozen,
            },
        );
    }

    /// Demote every ACTIVE P2P viewer of one session. The device leg that
    /// carried their channels is gone; until the viewer re-negotiates, the
    /// relayed kv>0 copies must flow again. Returns whether anything
    /// changed (callers recompute the active-sessions gauge once).
    fn demote_session_viewers_locked(
        inner: &mut HubInner,
        session_id: &str,
        cause: &'static str,
    ) -> bool {
        let Some(state) = inner.p2p.get_mut(session_id) else {
            return false;
        };
        let mut changed = false;
        for viewer in state.viewers.values_mut() {
            if viewer.active {
                viewer.active = false;
                viewer.last_update = Instant::now();
                metrics::inc_p2p_fallback(cause);
                changed = true;
            }
        }
        changed
    }

    /// Recompute `omt_p2p_active_sessions` after a batch demote (the normal
    /// STATE path refreshes it per change; a batch path owns the call).
    fn refresh_p2p_active_gauge_locked(inner: &HubInner) {
        let active = inner
            .p2p
            .values()
            .filter(|state| state.viewers.values().any(|viewer| viewer.active))
            .count();
        metrics::set_p2p_active_sessions(active);
    }

    pub fn remove_session_route(&self, session_id: &str) {
        let mut inner = self.inner.write().unwrap();
        Self::remove_session_route_locked(&mut inner, session_id);
    }

    /// Teardown twin of [`Self::repin_session_route_if_current`]: the epoch
    /// check and the removal share ONE hub write lock, so a status frame that
    /// already passed its pre-check cannot, after awaiting the DB, tear down
    /// state a transport that took over in the meantime just rebuilt. Returns
    /// false when the frame's transport is no longer the current registration
    /// — the caller must leave the route to its new owner.
    pub fn remove_session_route_if_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_epoch: i64,
    ) -> bool {
        let mut inner = self.inner.write().unwrap();
        if !Self::transport_epoch_is_current_locked(&inner, device_id, client_key, conn_epoch) {
            return false;
        }
        Self::remove_session_route_locked(&mut inner, session_id);
        true
    }

    /// [`Self::remove_session_route_if_current`] gated on channel identity
    /// (gitea#22) — the DB epoch a terminal-status handler carries can match
    /// a successor registration after a full disconnect→reconnect cycle
    /// re-numbers the row, letting a stale teardown delete the new
    /// transport's session state. `None` (legacy/test entry) degrades to the
    /// epoch gate.
    pub fn remove_session_route_if_sender_current(
        &self,
        session_id: &str,
        device_id: &str,
        client_key: &str,
        conn_tx: Option<&mpsc::Sender<OutFrame>>,
        conn_epoch: i64,
    ) -> bool {
        let Some(conn_tx) = conn_tx else {
            return self
                .remove_session_route_if_current(session_id, device_id, client_key, conn_epoch);
        };
        let mut inner = self.inner.write().unwrap();
        let is_current = inner
            .clients
            .get(device_id)
            .and_then(|device_map| device_map.get(client_key))
            .map(|entry| entry.tx.same_channel(conn_tx))
            .unwrap_or(false);
        if !is_current {
            return false;
        }
        Self::remove_session_route_locked(&mut inner, session_id);
        true
    }

    fn remove_session_route_locked(inner: &mut HubInner, session_id: &str) {
        inner.session_routes.remove(session_id);
        inner.session_activity.remove(session_id);
        inner.files_cwd.remove(session_id);
        inner.observer_channels.remove(session_id);
        inner.observer_streams.remove(session_id);
        // Re-aggregate instead of zeroing: other sessions may still be live.
        Self::refresh_observer_metrics_locked(inner, session_id);
    }

    pub fn session_client_metadata(
        &self,
        session_id: &str,
        device_id: &str,
    ) -> Option<(String, String)> {
        let inner = self.inner.read().unwrap();
        let key = match inner.session_routes.get(session_id) {
            Some(route) if route.device_id == device_id => route.client_key.as_str(),
            Some(_) => return None,
            None => "",
        };
        let client = inner.clients.get(device_id)?.get(key)?;
        Some((client.client_version.clone(), client.client_os.clone()))
    }

    /// Returns (device_id, client_key). Empty strings if not found.
    pub fn get_session_route(&self, session_id: &str) -> (String, String) {
        let inner = self.inner.read().unwrap();
        match inner.session_routes.get(session_id) {
            Some(r) => (r.device_id.clone(), r.client_key.clone()),
            None => (String::new(), String::new()),
        }
    }

    /// Seed the local debounce memo from the durable session row while routes
    /// are rebuilt after an omts restart or omtc reconnect. An active row gets
    /// one idle window of grace; fresh output refreshes the instant below.
    pub fn seed_session_activity(&self, session_id: &str, active: bool) {
        let mut inner = self.inner.write().unwrap();
        Self::seed_session_activity_locked(&mut inner, session_id, active);
    }

    /// Lock-held half for callers that must stay atomic with their route
    /// write (see `rebuild_session_route_if_sender_current`).
    fn seed_session_activity_locked(inner: &mut HubInner, session_id: &str, active: bool) {
        if session_id.is_empty() {
            return;
        }
        inner.session_activity.insert(
            session_id.to_string(),
            SessionActivityMemo {
                active,
                published: Some(active),
                last_output_at: Instant::now(),
            },
        );
    }

    /// Record real PTY output. Returns true only while the durable/pushed
    /// active transition still needs publishing.
    pub(super) fn note_session_output(&self, session_id: &str) -> bool {
        let now = Instant::now();
        let mut inner = self.inner.write().unwrap();
        let memo = inner
            .session_activity
            .entry(session_id.to_string())
            .or_insert(SessionActivityMemo {
                active: true,
                published: None,
                last_output_at: now,
            });
        memo.active = true;
        memo.last_output_at = now;
        memo.published != Some(true)
    }

    /// Apply an explicit transition marker from omtc. Returns true while the
    /// transition still needs durable/push publication.
    pub(super) fn note_session_activity_marker(&self, session_id: &str, active: bool) -> bool {
        let now = Instant::now();
        let mut inner = self.inner.write().unwrap();
        let memo = inner
            .session_activity
            .entry(session_id.to_string())
            .or_insert(SessionActivityMemo {
                active,
                published: None,
                last_output_at: now,
            });
        memo.active = active;
        if active {
            memo.last_output_at = now;
        }
        memo.published != Some(active)
    }

    /// Read-only twin of [`Self::note_session_activity_marker`]`(sid, false)`:
    /// whether an idle transition still needs publishing. The terminal
    /// teardown captures this verdict BEFORE the route removal wipes the memo
    /// — asking after it would re-create the memo and re-publish an idle
    /// transition the sweep already delivered — while the publication itself
    /// still waits for the teardown verdict.
    pub(super) fn session_activity_needs_idle_publish(&self, session_id: &str) -> bool {
        match self.inner.read().unwrap().session_activity.get(session_id) {
            Some(memo) => memo.published != Some(false),
            None => true,
        }
    }

    pub(super) fn mark_session_activity_published(&self, session_id: &str, active: bool) {
        let mut inner = self.inner.write().unwrap();
        if let Some(memo) = inner.session_activity.get_mut(session_id) {
            if memo.active == active {
                memo.published = Some(active);
            }
        }
    }

    pub(super) fn session_activity_is_active(&self, session_id: &str) -> Option<bool> {
        self.inner
            .read()
            .unwrap()
            .session_activity
            .get(session_id)
            .map(|memo| memo.active)
    }

    /// A quiet transition is first reserved in memory and then persisted.
    /// If routing or storage is temporarily unavailable, restore the overdue
    /// active state so the next node tick retries instead of leaving the
    /// durable activity bit stuck forever.
    pub(super) fn rearm_session_activity_idle_retry(&self, session_id: &str) {
        let mut inner = self.inner.write().unwrap();
        if let Some(memo) = inner.session_activity.get_mut(session_id) {
            if !memo.active && memo.published != Some(false) {
                memo.active = true;
            }
        }
    }

    /// Flip locally-observed active sessions after the quiet window. Storage
    /// and browser publication happen after releasing the hub lock.
    /// Sessions routed to an omtc that reports activity itself are exempt:
    /// that omtc owns the idle threshold and its markers drive transitions.
    pub(super) fn take_idle_activity_transitions(&self, now: Instant) -> Vec<String> {
        let mut inner = self.inner.write().unwrap();
        let marker_capable: std::collections::HashSet<String> = inner
            .session_activity
            .keys()
            .filter(|sid| Self::client_reports_activity_markers(&inner, sid))
            .cloned()
            .collect();
        let mut due = Vec::new();
        for (session_id, memo) in inner.session_activity.iter_mut() {
            if marker_capable.contains(session_id) {
                continue;
            }
            if memo.active && now.duration_since(memo.last_output_at) >= SESSION_ACTIVITY_IDLE_AFTER
            {
                memo.active = false;
                if memo.published != Some(false) {
                    due.push(session_id.clone());
                }
            }
        }
        due
    }

    /// gitea#34 (codex F3): sessions whose last RECEIVED activity state was
    /// never published — the marker dispatch hit a storage/lookup failure
    /// after recording it in the memo. Unlike the timeout inference above
    /// this does NOT skip marker-capable omtc: those omtc will not resend a
    /// marker they already enqueued, so this sweep is the only retry point.
    /// Seeded memos carry published=Some(state) and stay out.
    pub(super) fn unpublished_activity_states(&self) -> Vec<(String, bool)> {
        let inner = self.inner.read().unwrap();
        inner
            .session_activity
            .iter()
            .filter(|(_sid, memo)| memo.published != Some(memo.active))
            .map(|(sid, memo)| (sid.clone(), memo.active))
            .collect()
    }

    /// Whether the omtc currently routed for `session_id` reports output
    /// activity transitions itself (CLIENT >= ACTIVITY_REPORTING_CLIENT_VERSION).
    /// Unknown or unparseable versions conservatively count as legacy so the
    /// sweep keeps covering them.
    fn client_reports_activity_markers(inner: &HubInner, session_id: &str) -> bool {
        let Some(route) = inner.session_routes.get(session_id) else {
            return false;
        };
        let Some(device_map) = inner.clients.get(&route.device_id) else {
            return false;
        };
        let Some(entry) = device_map.get(&route.client_key) else {
            return false;
        };
        fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
            let mut parts = version.split('.');
            let (major, minor, patch) = (parts.next()?, parts.next()?, parts.next()?);
            Some((
                major.parse().ok()?,
                minor.parse().ok()?,
                patch.parse().ok()?,
            ))
        }
        parse_version(&entry.client_version).is_some_and(|v| v >= ACTIVITY_REPORTING_CLIENT_VERSION)
    }

    /// Record that a reconcile reported these sessions live and cancel any
    /// pending lost-candidacy for them.
    pub(super) fn note_reconcile_live(&self, live: &[String]) {
        let now = std::time::Instant::now();
        let mut inner = self.inner.write().unwrap();
        for sid in live {
            if sid.is_empty() {
                continue;
            }
            inner.reconcile_live_at.insert(sid.clone(), now);
            inner.lost_candidates.remove(sid);
        }
        inner
            .reconcile_live_at
            .retain(|_, t| now.duration_since(*t) < RECONCILE_LIVE_MEMO_TTL);
    }

    /// How many sessions the reconcile-live memo holds (tests: the memo must
    /// only ever contain sessions the server has a row for).
    #[cfg(test)]
    pub(super) fn reconcile_live_memo_len(&self) -> usize {
        self.inner.read().unwrap().reconcile_live_at.len()
    }

    /// Two-phase confirmation before marking a session lost. The FIRST
    /// reconcile that does not report a session only records a candidate;
    /// only a SUBSEQUENT reconcile that still does not report it confirms.
    /// A live report at any point cancels candidacy, and a recent live
    /// report (within RECONCILE_LIVE_MEMO_TTL) vetoes outright.
    ///
    /// Guards against stale/shadow transports racing the authoritative one
    /// (incident 2026-08-15: dual `omtc start` from the boot-cron race sent
    /// an empty reconcile seconds after the real transport reported live=5,
    /// flipping live sessions to `lost`).
    pub(super) fn confirm_lost_candidate(&self, session_id: &str) -> bool {
        let now = std::time::Instant::now();
        let mut inner = self.inner.write().unwrap();
        let recently_live = inner
            .reconcile_live_at
            .get(session_id)
            .is_some_and(|t| now.duration_since(*t) < RECONCILE_LIVE_MEMO_TTL);
        if recently_live {
            // Another transport reported this session live moments ago.
            inner.lost_candidates.remove(session_id);
            return false;
        }
        if inner.lost_candidates.remove(session_id).is_some() {
            true // second consecutive miss — confirm
        } else {
            inner.lost_candidates.insert(session_id.to_string(), now);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_relay::test_support::*;

    /// Codex round-7 P1 regression: the read pump carries only a
    /// WeakSender, so the hub's map entry stays the ONLY strong sender at
    /// rest. Every disconnect path (per-conn unregister, device-wide
    /// revoke, takeover force-close -- even when the explicit Close frame
    /// cannot be enqueued) relies on entry removal closing the channel;
    /// this pins that property in the presence of a read-pump-held handle.
    #[tokio::test]
    async fn removing_a_client_entry_closes_the_transport_despite_a_read_pump_weak_sender() {
        let hub = test_hub();
        let (mut rx1, tx1, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.43.0", "linux", "3.30.0");
        let (mut rx2, tx2, _) =
            hub.register_client_owned("dev1", "key2", "127.0.0.1", "3.43.0", "linux", "3.30.0");
        // What client_read_pump holds after the round-6/7 change.
        let weak1 = tx1.downgrade();
        let weak2 = tx2.downgrade();
        drop(tx1);
        drop(tx2);

        hub.unregister_client("dev1", "key1");
        assert!(
            rx1.recv().await.is_none(),
            "entry removal must close the channel even though the read pump holds a WeakSender"
        );
        assert!(weak1.upgrade().is_none());

        hub.disconnect_client("dev1");
        assert!(
            rx2.recv().await.is_none(),
            "device-wide disconnect must close the channel the same way"
        );
        assert!(weak2.upgrade().is_none());
    }

    #[test]
    fn same_process_requires_matching_numeric_pid() {
        let hub = test_hub();
        let reg = |key: &str| {
            hub.register_client_with_protocol("dev1", key, "127.0.0.1", "3.43.0", "linux", "3.30.0")
                .1
        };

        assert!(!reg("111"), "first registration has no previous pid");
        assert!(reg("111"), "same numeric pid reconnecting is a blip");
        assert!(!reg("222"), "different pid means the daemon restarted");
        assert!(
            !reg("default"),
            "the 'default' placeholder (pid param absent) never qualifies"
        );
        assert!(
            !reg("default"),
            "default-vs-default must still not report same_process"
        );
        assert!(!reg("abc"), "non-numeric client_key never qualifies");
    }

    #[test]
    fn same_process_pid_memo_is_per_device() {
        let hub = test_hub();
        let reg = |dev: &str, key: &str| {
            hub.register_client_with_protocol(dev, key, "127.0.0.1", "3.43.0", "linux", "3.30.0")
                .1
        };

        reg("dev1", "111");
        assert!(
            !reg("dev2", "111"),
            "dev2's first registration must not match dev1's pid memo"
        );
        assert!(reg("dev2", "111"), "dev2's own re-registration is a blip");
        assert!(
            reg("dev1", "111"),
            "dev1's memo is unaffected by dev2 traffic"
        );
    }

    #[test]
    fn same_process_pid_memo_survives_full_disconnect() {
        let hub = test_hub();
        let (rx, _) = hub.register_client_with_protocol(
            "dev1",
            "333",
            "127.0.0.1",
            "3.43.0",
            "linux",
            "3.30.0",
        );
        drop(rx);
        hub.unregister_client("dev1", "333");
        assert!(!hub.has_client_connected("dev1"));

        let (_, same) = hub.register_client_with_protocol(
            "dev1",
            "333",
            "127.0.0.1",
            "3.43.0",
            "linux",
            "3.30.0",
        );
        assert!(
            same,
            "pid memo must survive a full disconnect — that IS the WS-blip case"
        );
    }

    #[test]
    fn authorize_pubkey_ack_requires_expected_device_and_client_key() {
        let hub = test_hub();
        let request_id = 42;
        let mut rx =
            hub.register_pending_authorize_pubkey(request_id, "dev-expected", "key-expected");
        let ack = omt_common::proto::v3::AuthorizePubkeyAckBody {
            request_id,
            status: 0,
            error: String::new(),
            already_present: false,
            fingerprint: "SHA256:target".to_string(),
            warning: String::new(),
        };

        assert!(!hub.resolve_pending_authorize_pubkey(
            "dev-other",
            "key-expected",
            request_id,
            ack.clone()
        ));
        assert!(
            rx.try_recv().is_err(),
            "wrong device must leave waiter pending"
        );
        assert!(!hub.resolve_pending_authorize_pubkey(
            "dev-expected",
            "key-other",
            request_id,
            ack.clone()
        ));
        assert!(
            rx.try_recv().is_err(),
            "wrong client_key must leave waiter pending"
        );
        assert!(hub.resolve_pending_authorize_pubkey(
            "dev-expected",
            "key-expected",
            request_id,
            ack
        ));

        let got = rx.try_recv().expect("correct omtc should resolve waiter");
        assert_eq!(got.request_id, request_id);
    }

    #[test]
    fn device_rename_ack_requires_expected_device_and_client_key() {
        let hub = test_hub();
        let request_id = 77;
        let mut rx = hub.register_pending_rename(request_id, "dev-expected", "key-expected");
        let ack = omt_common::proto::v3::DeviceRenameAckBody {
            request_id,
            status: 0,
            error: String::new(),
            entry: None,
            deprecated_unsigned: false,
        };

        assert!(!hub.resolve_pending_rename("dev-other", "key-expected", request_id, ack.clone()));
        assert!(
            rx.try_recv().is_err(),
            "wrong device must leave waiter pending"
        );
        assert!(!hub.resolve_pending_rename("dev-expected", "key-other", request_id, ack.clone()));
        assert!(
            rx.try_recv().is_err(),
            "wrong client_key must leave waiter pending"
        );
        assert!(hub.resolve_pending_rename("dev-expected", "key-expected", request_id, ack));

        let got = rx.try_recv().expect("correct omtc should resolve waiter");
        assert_eq!(got.request_id, request_id);
    }

    #[test]
    fn session_rename_ack_requires_expected_device_and_client_key() {
        let hub = test_hub();
        let request_id = 88;
        let mut rx =
            hub.register_pending_session_rename(request_id, "dev-expected", "key-expected");
        let ack = omt_common::proto::v3::SessionRenameAckBody {
            request_id,
            status: 0,
            error: String::new(),
            entry: None,
            deprecated_unsigned: false,
        };

        assert!(!hub.resolve_pending_session_rename(
            "dev-other",
            "key-expected",
            request_id,
            ack.clone()
        ));
        assert!(
            rx.try_recv().is_err(),
            "wrong device must leave waiter pending"
        );
        assert!(!hub.resolve_pending_session_rename(
            "dev-expected",
            "key-other",
            request_id,
            ack.clone()
        ));
        assert!(
            rx.try_recv().is_err(),
            "wrong client_key must leave waiter pending"
        );
        assert!(hub.resolve_pending_session_rename(
            "dev-expected",
            "key-expected",
            request_id,
            ack
        ));

        let got = rx.try_recv().expect("correct omtc should resolve waiter");
        assert_eq!(got.request_id, request_id);
    }

    #[test]
    fn register_client_adds_to_hub() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        assert!(hub.has_client_connected("dev1"));
    }

    #[test]
    fn unregister_client_removes() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.unregister_client("dev1", "key1");
        assert!(!hub.has_client_connected("dev1"));
    }

    /// gitea#22: a same-key re-registration that landed while the OLD read
    /// pump was tearing down must survive the old pump's cleanup — the
    /// channel identity is the registration identity, and the old sender no
    /// longer matches the entry.
    #[test]
    fn unregister_client_if_sender_current_spares_a_replacement() {
        let hub = test_hub();
        let (_rx_old, tx_old, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.0", "linux", "3");
        let (_rx_new, tx_new, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.1", "linux", "3");
        hub.set_session_route("sess-a", "dev1", "key1");
        hub.seed_session_activity("sess-a", true);

        assert!(
            !hub.unregister_client_if_sender_current("dev1", "key1", Some(&tx_old)),
            "the old registration's teardown must be a no-op"
        );
        assert!(hub.has_client_connected("dev1"), "the replacement survives");
        assert_eq!(hub.get_session_route("sess-a").0, "dev1");

        assert!(
            hub.unregister_client_if_sender_current("dev1", "key1", Some(&tx_new)),
            "the current registration's teardown removes the entry"
        );
        assert!(!hub.has_client_connected("dev1"));
        assert_eq!(
            hub.get_session_route("sess-a").0,
            "",
            "routes and memos go with the current registration's teardown"
        );
        assert_eq!(hub.session_activity_is_active("sess-a"), None);
    }

    /// None (dead weak sender) is always a no-op: it can only mean the entry
    /// is gone or belongs to a newer registration.
    #[test]
    fn unregister_client_if_sender_current_none_is_a_noop() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        assert!(!hub.unregister_client_if_sender_current("dev1", "key1", None));
        assert!(hub.has_client_connected("dev1"));
    }

    /// gitea#22: the connect-time route rebuild runs after an `.await`ing DB
    /// list — a replacement in that window must not have its routes (nor its
    /// fresh activity replay) clobbered by the older loop.
    #[test]
    fn rebuild_session_route_is_sender_gated() {
        let hub = test_hub();
        let (_rx_old, tx_old, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.0", "linux", "3");
        let (_rx_new, tx_new, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.1", "linux", "3");

        assert!(
            !hub.rebuild_session_route_if_sender_current("sess-a", "dev1", "key1", &tx_old, true),
            "the older loop's rebuild must stand down"
        );
        assert_eq!(
            hub.get_session_route("sess-a").0,
            "",
            "no route written by the stale loop"
        );

        assert!(
            hub.rebuild_session_route_if_sender_current("sess-a", "dev1", "key1", &tx_new, true)
        );
        assert_eq!(hub.get_session_route("sess-a").0, "dev1");
        assert_eq!(
            hub.session_activity_is_active("sess-a"),
            Some(true),
            "the durable activity truth is seeded with the route, atomically"
        );
    }

    /// gitea#22: the DB epoch is NOT a registration identity (the row is
    /// deleted on disconnect and a fresh claim re-numbers from 1), so the
    /// frame-path repin gates on channel identity when the dispatch carries
    /// the connection's own sender.
    #[test]
    fn repin_session_route_sender_gate_beats_epoch_reuse() {
        let hub = test_hub();
        // "Old" registration claims epoch 1, then goes away entirely
        // (entry removed); the successor registers and ALSO claims epoch 1
        // (row deleted in between re-numbered from 1). The old sender is a
        // zombie that outlived its entry.
        let (_rx_old, tx_old, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.0", "linux", "3");
        hub.unregister_client("dev1", "key1");
        let (_rx_new, tx_new, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.1", "linux", "3");
        hub.set_client_conn_epoch("dev1", "key1", 1);

        // With the epoch gate this stale frame would match (1 == 1); the
        // sender gate must refuse it.
        assert!(
            hub.repin_session_route_if_current("sess-a", "dev1", "key1", 1),
            "sanity: the epoch gate cannot distinguish this reuse"
        );
        hub.remove_session_route("sess-a");
        assert!(
            !hub.repin_session_route_if_sender_current("sess-a", "dev1", "key1", &tx_old),
            "the stale channel must not re-pin a route onto itself"
        );
        assert_eq!(hub.get_session_route("sess-a").0, "");
        assert!(
            hub.repin_session_route_if_sender_current("sess-a", "dev1", "key1", &tx_new),
            "the current channel pins normally"
        );
        assert_eq!(hub.get_session_route("sess-a").0, "dev1");
    }

    /// gitea#22: an epoch stamp from a claim that raced a same-key
    /// replacement must not land on the successor's entry.
    #[test]
    fn set_client_conn_epoch_is_sender_gated() {
        let hub = test_hub();
        let (_rx_old, tx_old, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.0", "linux", "3");
        let (_rx_new, tx_new, _) =
            hub.register_client_owned("dev1", "key1", "127.0.0.1", "3.0.1", "linux", "3");

        assert!(
            !hub.set_client_conn_epoch_if_sender_current("dev1", "key1", &tx_old, 7),
            "the older claim must not stamp the successor entry"
        );
        assert_eq!(hub.client_conn_epoch("dev1", "key1"), Some(0));

        assert!(hub.set_client_conn_epoch_if_sender_current("dev1", "key1", &tx_new, 9));
        assert_eq!(hub.client_conn_epoch("dev1", "key1"), Some(9));
    }

    #[test]
    fn unregister_client_drops_its_routes_and_activity_memos() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "3.48.2", "linux");
        hub.set_session_route("sess-a", "dev1", "key1");
        hub.set_session_route("sess-other", "dev2", "key2");
        hub.inner.write().unwrap().session_activity.insert(
            "sess-a".into(),
            SessionActivityMemo {
                active: true,
                published: Some(true),
                last_output_at: Instant::now(),
            },
        );

        hub.unregister_client("dev1", "key1");

        assert_eq!(hub.get_session_route("sess-a").0, "");
        assert_eq!(hub.session_activity_is_active("sess-a"), None);
        // Routes owned by other transports survive.
        assert_eq!(hub.get_session_route("sess-other").0, "dev2");
    }

    /// 2026-11-22 mobile freeze: omtc's transport reset tears its P2P state
    /// down WITHOUT a STATE(fallback) (the outgoing path is what resets), so
    /// the hub must demote the dead device's viewers itself — otherwise the
    /// relay filter keeps swallowing the session's kv>0 frames until the 90 s
    /// stale sweep (viewer-side: ~30 s of frozen terminal).
    #[test]
    fn unregister_client_demotes_p2p_viewers_for_its_sessions() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "3.48.2", "linux");
        hub.set_session_route("sess-a", "dev1", "key1");
        hub.set_session_route("sess-other", "dev2", "key2");
        {
            let mut inner = hub.inner.write().unwrap();
            let mut owned = p2p::P2pSessionState::default();
            owned.viewers.insert(7, p2p::P2pViewerState {
                active: true,
                last_update: Instant::now(),
            });
            inner.p2p.insert("sess-a".into(), owned);
            let mut other = p2p::P2pSessionState::default();
            other.viewers.insert(9, p2p::P2pViewerState {
                active: true,
                last_update: Instant::now(),
            });
            inner.p2p.insert("sess-other".into(), other);
        }

        hub.unregister_client("dev1", "key1");

        let inner = hub.inner.read().unwrap();
        assert!(
            !inner.p2p["sess-a"].viewers[&7].active,
            "device-lost must reopen relay delivery for its viewers"
        );
        assert!(
            inner.p2p["sess-other"].viewers[&9].active,
            "another device's viewer must not be touched"
        );
    }

    /// A route moving to a different transport (restarted omtc, key
    /// takeover) has the same consequence as a device unregister: the old
    /// channels are gone and their viewers must fall back to the relay.
    /// Same-key reconnects keep their channels.
    #[test]
    fn route_rebind_to_another_transport_demotes_old_viewers() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "3.48.2", "linux");
        hub.register_client("dev1", "key2", "127.0.0.1", "3.48.2", "linux");
        hub.set_session_route("sess-a", "dev1", "key1");
        {
            let mut inner = hub.inner.write().unwrap();
            let mut state = p2p::P2pSessionState::default();
            state.viewers.insert(7, p2p::P2pViewerState {
                active: true,
                last_update: Instant::now(),
            });
            inner.p2p.insert("sess-a".into(), state);
        }

        // Same key re-pin (same-process reconnect) keeps the channel.
        hub.set_session_route("sess-a", "dev1", "key1");
        assert!(hub.inner.read().unwrap().p2p["sess-a"].viewers[&7].active);

        hub.set_session_route("sess-a", "dev1", "key2");
        assert!(
            !hub.inner.read().unwrap().p2p["sess-a"].viewers[&7].active,
            "the old transport's channel cannot outlive its route"
        );
    }

    /// A same-key re-registration is still a NEW transport: omtc resets
    /// every P2P attempt at the start of each connect iteration, so the
    /// previous channel is gone even though key (pid) and route are
    /// unchanged (#208 device-restart shape). The old channel's late
    /// unregister is refused by #22, so this registration path is the only
    /// place that can demote in time.
    #[test]
    fn same_key_reregistration_demotes_viewers_and_keeps_new_entry() {
        let hub = test_hub();
        // Numeric key: same_process requires a pid-shaped client key.
        let (_rx1, tx1, _) = hub.register_client_owned(
            "dev1", "4242", "127.0.0.1", "3.48.2", "linux", "3.30.0",
        );
        hub.set_session_route("sess-a", "dev1", "4242");
        {
            let mut inner = hub.inner.write().unwrap();
            let mut state = p2p::P2pSessionState::default();
            state.viewers.insert(7, p2p::P2pViewerState {
                active: true,
                last_update: Instant::now(),
            });
            inner.p2p.insert("sess-a".into(), state);
        }

        let (_rx2, tx2, same_process) = hub.register_client_owned(
            "dev1", "4242", "127.0.0.1", "3.48.2", "linux", "3.30.0",
        );
        assert!(same_process, "same pid is still the same process identity");
        assert!(
            !hub.inner.read().unwrap().p2p["sess-a"].viewers[&7].active,
            "a replaced transport's channel cannot stay active behind the relay filter"
        );

        // #22: the OLD channel's teardown must not clean the new entry, and
        // the new registration is the one that unregisters.
        assert!(!hub.unregister_client_if_sender_current("dev1", "4242", Some(&tx1)));
        assert!(hub.get_session_route("sess-a").0 == "dev1");
        assert!(hub.unregister_client_if_sender_current("dev1", "4242", Some(&tx2)));
    }

    #[test]
    fn set_session_route_maps() {
        let hub = test_hub();
        hub.set_session_route("sess1", "dev1", "key1");
        let (device_id, client_key) = hub.get_session_route("sess1");
        assert_eq!(device_id, "dev1");
        assert_eq!(client_key, "key1");
    }

    #[test]
    fn session_route_not_found_returns_empty() {
        let hub = test_hub();
        let (device_id, client_key) = hub.get_session_route("unknown_session");
        assert_eq!(device_id, "");
        assert_eq!(client_key, "");
    }

    #[test]
    fn connected_device_ids_lists_all() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.register_client("dev2", "key1", "127.0.0.2", "2.0.0", "linux");
        let mut ids = hub.connected_device_ids();
        ids.sort();
        assert_eq!(ids, vec!["dev1", "dev2"]);
    }

    #[test]
    fn per_key_independent_clients() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.register_client_with_protocol("dev1", "key2", "127.0.0.1", "2.0.0", "linux", "3.39.0");
        hub.register_client("dev2", "other", "127.0.0.1", "2.0.0", "linux");
        assert_eq!(hub.connected_client_count(), 3);
        assert_eq!(hub.clients_for_device("dev1").len(), 2);
        assert_eq!(hub.connected_client_keys().len(), 3);
        hub.unregister_client("dev1", "key1");
        assert!(hub.has_client_connected("dev1"));
        assert_eq!(hub.client_key_for_device("dev1").as_deref(), Some("key2"));
        assert_eq!(hub.protocol_for_device("dev1").as_deref(), Some("3.39.0"));
        hub.unregister_client("dev1", "key2");
        assert!(!hub.has_client_connected("dev1"));
        assert_eq!(hub.client_key_for_device("dev1"), None);
        assert_eq!(hub.connected_client_count(), 1);
        assert!(hub.clients_for_device("dev1").is_empty());
        assert_eq!(hub.protocol_for_device("dev1"), None);
    }

    #[tokio::test]
    async fn concurrent_register_unregister_no_deadlock() {
        let hub = Arc::new(test_hub());
        let mut handles = Vec::new();
        for i in 0..20 {
            let hub = hub.clone();
            let device_id = format!("dev{}", i);
            let handle = tokio::spawn(async move {
                hub.register_client(&device_id, "key1", "127.0.0.1", "2.0.0", "linux");
                hub.unregister_client(&device_id, "key1");
            });
            handles.push(handle);
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::future::join_all(handles),
        )
        .await;
        assert!(result.is_ok(), "concurrent register/unregister deadlocked");
    }

    #[test]
    fn set_session_route_overwrites_on_takeover() {
        let hub = test_hub();
        hub.set_session_route("sess-1", "dev1", "key-1");
        // Overwrite route — simulates takeover updating the route to the new key.
        hub.set_session_route("sess-1", "dev1", "key-2");
        let (device_id, client_key) = hub.get_session_route("sess-1");
        assert_eq!(device_id, "dev1");
        assert_eq!(client_key, "key-2");
    }

    #[test]
    fn remove_session_route_clears() {
        let hub = test_hub();
        hub.set_session_route("sess-1", "dev1", "key-1");
        hub.remove_session_route("sess-1");
        let (device_id, client_key) = hub.get_session_route("sess-1");
        assert_eq!(device_id, "");
        assert_eq!(client_key, "");
    }

    #[test]
    fn disconnect_client_removes_all_keys() {
        let hub = test_hub();
        hub.register_client("dev1", "key-1", "127.0.0.1", "2.0.0", "linux");
        hub.register_client("dev1", "key-2", "127.0.0.1", "2.0.0", "linux");
        assert!(hub.has_client_connected("dev1"));
        hub.disconnect_client("dev1");
        assert!(!hub.has_client_connected("dev1"));
    }

    #[test]
    fn register_same_key_replaces_old() {
        let hub = test_hub();
        // First registration — keep the old receiver.
        let mut old_rx = hub.register_client("dev1", "key-1", "127.0.0.1", "2.0.0", "linux");
        // Second registration with same key — drops the old Sender.
        let _new_rx = hub.register_client("dev1", "key-1", "127.0.0.1", "2.0.0", "linux");
        // The old channel should now be closed: try_recv returns a Disconnected error.
        assert!(
            old_rx.try_recv().is_err(),
            "old rx should be closed after re-registration with same key"
        );
    }

    #[test]
    fn multiple_sessions_same_device() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess-A", "dev1", "key1");
        hub.set_session_route("sess-B", "dev1", "key1");
        hub.set_session_route("sess-C", "dev1", "key1");
        for sess in ["sess-A", "sess-B", "sess-C"] {
            let (device_id, client_key) = hub.get_session_route(sess);
            assert_eq!(device_id, "dev1", "wrong device for {}", sess);
            assert_eq!(client_key, "key1", "wrong key for {}", sess);
        }
    }

    #[test]
    fn remove_one_session_preserves_others() {
        let hub = test_hub();
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.set_session_route("sess-A", "dev1", "key1");
        hub.set_session_route("sess-B", "dev1", "key1");
        hub.set_session_route("sess-C", "dev1", "key1");
        hub.remove_session_route("sess-B");
        // B is gone
        let (d, _k) = hub.get_session_route("sess-B");
        assert_eq!(d, "", "sess-B should be removed");
        // A and C still intact
        for sess in ["sess-A", "sess-C"] {
            let (device_id, _) = hub.get_session_route(sess);
            assert_eq!(device_id, "dev1", "{} should still be routed", sess);
        }
    }

    #[tokio::test]
    async fn concurrent_session_create_and_list() {
        let hub = Arc::new(test_hub());
        hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        let mut handles = Vec::new();
        for i in 0..10usize {
            let hub = hub.clone();
            let handle = tokio::spawn(async move {
                let sess = format!("sess-{}", i);
                hub.set_session_route(&sess, "dev1", "key1");
                let (device_id, _) = hub.get_session_route(&sess);
                assert_eq!(device_id, "dev1");
            });
            handles.push(handle);
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::future::join_all(handles),
        )
        .await;
        assert!(result.is_ok(), "concurrent session create/list timed out");
        // All joins succeeded
        for join_result in result.unwrap() {
            join_result.expect("task panicked");
        }
    }

    #[tokio::test]
    async fn concurrent_register_and_disconnect() {
        let hub = Arc::new(test_hub());
        let mut handles = Vec::new();
        for i in 0..10usize {
            let hub = hub.clone();
            let handle = tokio::spawn(async move {
                let device_id = format!("dev-{}", i);
                hub.register_client(&device_id, "key1", "127.0.0.1", "2.0.0", "linux");
                hub.disconnect_client(&device_id);
                assert!(!hub.has_client_connected(&device_id));
            });
            handles.push(handle);
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::future::join_all(handles),
        )
        .await;
        assert!(result.is_ok(), "concurrent register/disconnect deadlocked");
        for join_result in result.unwrap() {
            join_result.expect("task panicked");
        }
    }

    #[test]
    fn disconnect_client_with_close_pushes_close_frame() {
        let hub = test_hub();
        let mut rx = hub.register_client("dev1", "key1", "127.0.0.1", "2.0.0", "linux");
        hub.disconnect_client_with_close("dev1", CLOSE_TAKEOVER_EVICTED, "takeover_evicted");
        let received = rx.try_recv().expect("close frame should be enqueued");
        assert_eq!(
            received,
            OutFrame::Close {
                code: CLOSE_TAKEOVER_EVICTED,
                reason: "takeover_evicted".to_string(),
            }
        );
        assert!(
            !hub.has_client_connected("dev1"),
            "client should be unregistered after close"
        );
    }
}
