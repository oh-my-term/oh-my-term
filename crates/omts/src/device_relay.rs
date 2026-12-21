//! Rendezvous for registered devices. Only the two endpoints interpret the
//! end-to-end application frames.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use dashmap::DashMap;
use omts_storage::DeviceAccess;
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot, watch};
use uuid::Uuid;

pub(crate) struct Registration<'a> {
    pub node_id: u16,
    pub remote_addr: &'a str,
    pub client_version: &'a str,
    pub client_os: &'a str,
}

pub(crate) const PROTOCOL: &str = "omt-device-relay-v1";
const VIEWER_LIMIT: usize = 16;
const PAIR_TIMEOUT: Duration = Duration::from_secs(12);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(15);
const PONG_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Default)]
pub(crate) struct DeviceRelay {
    controls: DashMap<String, Arc<Control>>,
    registrations: [Mutex<()>; 32],
}

pub(crate) struct Control {
    opens: mpsc::Sender<Uuid>,
    pending: DashMap<Uuid, oneshot::Sender<WebSocket>>,
    viewers: Semaphore,
    epoch: std::sync::OnceLock<i64>,
    evicted: watch::Sender<bool>,
}

impl DeviceRelay {
    pub(crate) fn control(&self, device_id: &str) -> Option<Arc<Control>> {
        let control = self.controls.get(device_id)?.clone();
        control.epoch.get()?;
        (!control.opens.is_closed() && !*control.evicted.borrow()).then_some(control)
    }

    pub(crate) fn disconnect(&self, device_id: &str) {
        if let Some((_, control)) = self.controls.remove(device_id) {
            control.evict();
        }
    }

    pub(crate) async fn register(
        &self,
        store: &omts_storage::Store,
        device: DeviceAccess,
        info: Registration<'_>,
        socket: WebSocket,
    ) {
        let (opens, requests) = mpsc::channel(VIEWER_LIMIT);
        let (evicted, mut evicted_rx) = watch::channel(false);
        let control = Arc::new(Control {
            opens,
            pending: DashMap::new(),
            viewers: Semaphore::new(VIEWER_LIMIT),
            epoch: std::sync::OnceLock::new(),
            evicted,
        });
        // Publish controls in the same order in which their database epochs
        // were acquired. A failed claim leaves the current control in place.
        let mut hash = DefaultHasher::new();
        device.id.hash(&mut hash);
        let stripe = (hash.finish() as usize) % self.registrations.len();
        let registration = self.registrations[stripe].lock().await;
        let epoch = match store
            .claim_device_connection_with_relay(
                &device.id,
                info.node_id,
                info.remote_addr,
                info.client_version,
                info.client_os,
                true,
            )
            .await
        {
            Ok(epoch) => epoch,
            Err(error) => {
                tracing::warn!(%error, device_id = %device.id, "claiming device relay route");
                return;
            }
        };
        if !info.client_version.is_empty() || !info.client_os.is_empty() {
            if let Err(error) = store
                .update_device_client_metadata(&device.id, info.client_version, info.client_os)
                .await
            {
                tracing::warn!(%error, device_id = %device.id, "updating device relay client metadata");
            }
        }
        let _ = control.epoch.set(epoch);
        if let Some(previous) = self.controls.insert(device.id.clone(), control.clone()) {
            previous.evict();
        }
        drop(registration);

        serve_control(store, info.node_id, &device, epoch, socket, requests, &mut evicted_rx).await;
        if let Err(error) = store.release_device_connection(&device.id, epoch).await {
            tracing::warn!(%error, device_id = %device.id, "releasing device relay route");
        }
        control.evict();
        self.controls
            .remove_if(&device.id, |_, current| Arc::ptr_eq(current, &control));
    }
}

async fn wait_evicted(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

impl Control {
    fn evict(&self) {
        let _ = self.evicted.send(true);
    }

    pub(crate) fn has_ticket(&self, ticket: Uuid) -> bool {
        self.pending.contains_key(&ticket)
    }

    pub(crate) fn attach(&self, ticket: Uuid, socket: WebSocket) {
        if let Some((_, waiter)) = self.pending.remove(&ticket) {
            let _ = waiter.send(socket);
        }
    }

    pub(crate) async fn forward(&self, viewer: WebSocket, revoked: impl std::future::Future<Output = ()>) {
        let Ok(_permit) = self.viewers.try_acquire() else {
            return;
        };
        let mut evicted = self.evicted.subscribe();
        if *evicted.borrow() {
            return;
        }
        let ticket = Uuid::new_v4();
        let (send, recv) = oneshot::channel();
        self.pending.insert(ticket, send);
        let paired = if self.opens.try_send(ticket).is_ok() {
            tokio::select! {
                _ = self.opens.closed() => None,
                _ = wait_evicted(&mut evicted) => None,
                socket = tokio::time::timeout(PAIR_TIMEOUT, recv) => socket.ok().and_then(Result::ok),
            }
        } else {
            None
        };
        self.pending.remove(&ticket);
        if let Some(device) = paired {
            tokio::select! {
                _ = self.opens.closed() => {},
                _ = wait_evicted(&mut evicted) => {},
                _ = forward_binary(viewer, device) => {},
                _ = revoked => {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use omt_common::models::Device;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message, client::IntoClientRequest},
    };

    use super::*;
    use crate::test_utils::{create_user_and_cookie, test_server};

    #[tokio::test]
    async fn registered_relay_pairs_only_device_owner_and_carries_opaque_frames() {
        let server = test_server().await;
        let owner = create_user_and_cookie(&server, "owner-relay", "relay-owner", "user").await;
        let other = create_user_and_cookie(&server, "other-relay", "relay-other", "user").await;
        let device_id = "device-relay-test";
        let device_token = "device-relay-test-token";
        let now = chrono::Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "Relay test device".into(),
                registration_token_hash: "unused-registration-hash".into(),
                device_token_hash: crate::auth::hash_token(device_token),
                ..omts_storage::test_support::device(device_id, "owner-relay", now)
            })
            .await
            .unwrap();
        let previous = omt_common::models::TerminalSession {
            name: "Existing shell".into(),
            group_name: "Work".into(),
            cmd: String::new(),
            args: String::new(),
            env: String::new(),
            activity_updated_at: Some(now),
            pending: true,
            ..omts_storage::test_support::session("existing-session", "owner-relay", device_id, now)
        };
        server
            .state
            .store
            .create_terminal_session(&previous)
            .await
            .unwrap();
        let handoff = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/devices/self/catalog-handoff",
                server.url()
            ))
            .header("X-Device-Token", device_token)
            .send()
            .await
            .unwrap();
        assert_eq!(handoff.status(), reqwest::StatusCode::OK);
        let catalog: serde_json::Value = handoff.json().await.unwrap();
        assert_eq!(catalog["sessions"][0]["id"], previous.id);
        assert_eq!(catalog["sessions"][0]["group_name"], previous.group_name);
        assert_eq!(catalog["sessions"][0]["pending"], true);
        assert_eq!(catalog["sessions"][0]["activity_completed_unread"], true);
        assert!(
            server
                .state
                .store
                .get_terminal_session("owner-relay", &previous.id)
                .await
                .is_err()
        );
        assert!(
            server
                .state
                .store
                .claim_device_connection(device_id, 1, "", "", "")
                .await
                .is_err()
        );
        let base = server.url().replace("http://", "ws://");
        let device_request = |uri: String| {
            let mut request = uri.into_client_request().unwrap();
            request.headers_mut().insert(
                "sec-websocket-protocol",
                format!("omt, {PROTOCOL}, device-token.{device_token}")
                    .parse()
                    .unwrap(),
            );
            request
        };
        let legacy_post = reqwest::Client::new()
            .post(format!("{}/api/v1/terminal/sessions", server.url()))
            .header("Cookie", &owner)
            .header("Origin", server.url())
            .json(&serde_json::json!({"device_id": device_id}))
            .send()
            .await
            .unwrap();
        assert_eq!(legacy_post.status(), reqwest::StatusCode::CONFLICT);
        let error: serde_json::Value = legacy_post.json().await.unwrap();
        assert_eq!(error["error"], "device_catalog_migrated");
        let legacy_ws = connect_async(device_request(format!("{base}/ws/client")))
            .await
            .unwrap_err();
        assert!(
            matches!(legacy_ws, tokio_tungstenite::tungstenite::Error::Http(response)
                if response.status().as_u16() == 409)
        );
        let viewer_request = |cookie: &str| {
            let mut request = format!("{base}/ws/device/{device_id}")
                .into_client_request()
                .unwrap();
            request
                .headers_mut()
                .insert("cookie", cookie.parse().unwrap());
            request
        };
        let (mut control, response) =
            connect_async(device_request(format!("{base}/ws/device-relay")))
                .await
                .unwrap();
        assert_eq!(
            response.headers().get("sec-websocket-protocol").unwrap(),
            PROTOCOL
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while server.state.hub.device_relay.control(device_id).is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("device registered in relay");
        let denial = connect_async(viewer_request(&other)).await.unwrap_err();
        assert!(
            matches!(denial, tokio_tungstenite::tungstenite::Error::Http(response)
            if response.status().as_u16() == 404)
        );
        let (mut viewer, _) = connect_async(viewer_request(&owner)).await.unwrap();
        let request = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match control.next().await.unwrap().unwrap() {
                    Message::Text(text) => return text,
                    Message::Ping(_) => control.flush().await.unwrap(),
                    other => panic!("unexpected relay control message: {other:?}"),
                }
            }
        })
        .await
        .expect("received relay ticket");
        let (_, ticket) = request.split_once('/').unwrap();
        let (mut device, _) = connect_async(device_request(format!(
            "{base}/ws/device-relay?ticket={ticket}"
        )))
        .await
        .unwrap();
        async fn binary<S>(
            stream: &mut tokio_tungstenite::WebSocketStream<S>,
        ) -> tokio_tungstenite::tungstenite::Bytes
        where
            S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match stream.next().await.unwrap().unwrap() {
                        Message::Binary(data) => return data,
                        Message::Ping(_) => stream.flush().await.unwrap(),
                        other => panic!("unexpected WebSocket message: {other:?}"),
                    }
                }
            })
            .await
            .expect("received binary data")
        }
        viewer
            .send(Message::Binary(vec![0x19, 0x80, 0x23].into()))
            .await
            .unwrap();
        assert_eq!(binary(&mut device).await.as_ref(), [0x19, 0x80, 0x23]);
        device
            .send(Message::Binary(vec![0x20, 0x07].into()))
            .await
            .unwrap();
        assert_eq!(binary(&mut viewer).await.as_ref(), [0x20, 0x07]);

        // Post-handoff legacy write guards: late activity / unscoped delete /
        // mark_device_sessions_exited must not mutate or remove handed-off rows,
        // so handoff retries remain idempotent.
        server
            .state
            .store
            .update_terminal_session_activity(&previous.id, true)
            .await
            .unwrap();
        server
            .state
            .store
            .delete_terminal_session_unscoped(&previous.id)
            .await
            .unwrap();
        assert_eq!(
            server
                .state
                .store
                .mark_device_sessions_exited(device_id)
                .await
                .unwrap(),
            0
        );
        let retry_handoff = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/devices/self/catalog-handoff",
                server.url()
            ))
            .header("X-Device-Token", device_token)
            .send()
            .await
            .unwrap();
        assert_eq!(retry_handoff.status(), reqwest::StatusCode::OK);
        let retry_catalog: serde_json::Value = retry_handoff.json().await.unwrap();
        assert_eq!(retry_catalog["sessions"][0]["id"], previous.id);
        assert_eq!(retry_catalog["sessions"][0]["status"], "running");

        // Reconnecting device control immediately evicts the stale control
        // instead of blocking for 45s.
        let (mut control2, _) =
            connect_async(device_request(format!("{base}/ws/device-relay")))
                .await
                .unwrap();
        let old_closed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(Ok(msg)) = control.next().await {
                if matches!(msg, Message::Close(_)) {
                    break;
                }
            }
        })
        .await;
        assert!(old_closed.is_ok(), "stale control should be evicted immediately");
        tokio::time::timeout(Duration::from_secs(5), async {
            while server.state.hub.device_relay.control(device_id).is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("reconnected control registered in relay");

        let epoch_before = *server.state.hub.device_relay.control(device_id)
            .unwrap().epoch.get().unwrap();
        let (third, fourth) = tokio::join!(
            connect_async(device_request(format!("{base}/ws/device-relay"))),
            connect_async(device_request(format!("{base}/ws/device-relay"))),
        );
        let (mut control3, _) = third.unwrap();
        let (mut control4, _) = fourth.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let current = server.state.hub.device_relay.control(device_id);
                if current.as_ref().and_then(|control| control.epoch.get()) == Some(&(epoch_before + 2)) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("latest database epoch must be available on the local relay");
        let route = server.state.store.get_device_route(device_id).await.unwrap().unwrap();
        assert_eq!(route.conn_epoch, epoch_before + 2);

        // hub.disconnect_client must also tear down device_relay immediately.
        server.state.hub.disconnect_client(device_id);
        assert!(server.state.hub.device_relay.control(device_id).is_none());
        let evicted_closed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(Ok(msg)) = control2.next().await {
                if matches!(msg, Message::Close(_)) {
                    break;
                }
            }
        })
        .await;
        assert!(evicted_closed.is_ok(), "disconnect_client must close device_relay control");
        let new_controls_closed = tokio::time::timeout(Duration::from_secs(3), async {
            let wait_for_close = async |socket: &mut tokio_tungstenite::WebSocketStream<_>| {
                while let Some(Ok(msg)) = socket.next().await {
                    if matches!(msg, Message::Close(_)) {
                        break;
                    }
                }
            };
            tokio::join!(wait_for_close(&mut control3), wait_for_close(&mut control4));
        })
        .await;
        assert!(new_controls_closed.is_ok(), "both replaced and disconnected controls must close");
        drop((viewer, device));
        assert!(
            server
                .state
                .store
                .list_terminal_sessions("owner-relay")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn ws_device_uses_dedicated_per_user_bucket_not_read_limit() {
        let server = test_server().await;
        let owner = create_user_and_cookie(&server, "owner-ws-rl", "relay-rl", "user").await;
        // Drain the shared per-IP read_limit completely; authenticated /ws/device
        // must NOT fail with 429 from read_limit (returns 404 for unknown device).
        while server.state.read_limit.allow("127.0.0.1") {}
        let resp = reqwest::Client::new()
            .get(format!("http://{}/ws/device/nonexistent", server.addr))
            .header("Cookie", &owner)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header(
                "Sec-WebSocket-Key",
                tokio_tungstenite::tungstenite::handshake::client::generate_key(),
            )
            .send()
            .await
            .expect("ws/device probe");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::NOT_FOUND,
            "exhausting read_limit must not 429 authenticated /ws/device requests"
        );

        // Now drain the user's dedicated device_ws_limit and verify 429 kicks in.
        while server
            .state
            .device_ws_limit
            .allow("device-ws:owner-ws-rl")
        {}
        let limited = reqwest::Client::new()
            .get(format!("http://{}/ws/device/nonexistent", server.addr))
            .header("Cookie", &owner)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header(
                "Sec-WebSocket-Key",
                tokio_tungstenite::tungstenite::handshake::client::generate_key(),
            )
            .send()
            .await
            .expect("ws/device rate-limited probe");
        assert_eq!(limited.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn ws_device_returns_404_not_503_when_active_device_is_offline() {
        let server = test_server().await;
        let owner = create_user_and_cookie(&server, "owner-offline", "relay-offline", "user").await;
        let now = chrono::Utc::now();
        server
            .state
            .store
            .create_device(&Device {
                name: "Offline Box".into(),
                registration_token_hash: "unused-reg".into(),
                device_token_hash: crate::auth::hash_token("tok-offline"),
                ..omts_storage::test_support::device("dev-offline-404", "owner-offline", now)
            })
            .await
            .unwrap();
        let resp = reqwest::Client::new()
            .get(format!("http://{}/ws/device/dev-offline-404", server.addr))
            .header("Cookie", &owner)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header(
                "Sec-WebSocket-Key",
                tokio_tungstenite::tungstenite::handshake::client::generate_key(),
            )
            .send()
            .await
            .expect("ws/device offline probe");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::NOT_FOUND,
            "offline device relay must return 404 (not 503, which poisons nginx omts_pool)"
        );
    }
}

async fn serve_control(
    store: &omts_storage::Store,
    node_id: u16,
    device: &DeviceAccess,
    epoch: i64,
    mut socket: WebSocket,
    mut requests: mpsc::Receiver<Uuid>,
    evicted: &mut watch::Receiver<bool>,
) {
    // Emit an immediate Ping once the DB route claim and local Hub control
    // registration are both live so omtc only reports takeover readiness after
    // viewers can actually be routed to this device.
    if !send(&mut socket, Message::Ping(axum::body::Bytes::from_static(b"ready"))).await {
        return;
    }
    let first_ping = tokio::time::Instant::now() + HEARTBEAT;
    let mut heartbeat = tokio::time::interval_at(first_ping, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_pong = tokio::time::Instant::now();
    loop {
        let next = tokio::select! {
            _ = wait_evicted(evicted) => {
                let _ = send(&mut socket, Message::Close(Some(CloseFrame {
                    code: 4001,
                    reason: "evicted".into(),
                }))).await;
                break;
            }
            _ = heartbeat.tick() => {
                let current = store.get_device_by_id(&device.user_id, &device.id).await;
                let owner = store.get_user_access(&device.user_id).await;
                if last_pong.elapsed() >= PONG_TIMEOUT
                    || !current.is_ok_and(|row| row.status == "active" && row.device_token_hash == device.device_token_hash)
                    || !owner.is_ok_and(|row| row.status == "active")
                    || !matches!(store.refresh_device_last_seen(&device.id, epoch).await, Ok(true))
                {
                    break;
                }
                Message::Ping(axum::body::Bytes::new())
            }
            Some(ticket) = requests.recv() => {
                if !store.get_device_route(&device.id).await
                    .is_ok_and(|route| route.is_some_and(|route| route.conn_epoch == epoch))
                {
                    break;
                }
                Message::Text(format!("{}/{}", node_id, ticket.simple()).into())
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Pong(_))) => {
                    last_pong = tokio::time::Instant::now();
                    continue;
                }
                Some(Ok(Message::Ping(_))) => continue,
                _ => break,
            },
        };
        if !send(&mut socket, next).await {
            break;
        }
    }
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn forward_binary(mut viewer: WebSocket, mut device: WebSocket) {
    let mut heartbeat = tokio::time::interval(HEARTBEAT);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_viewer_pong = tokio::time::Instant::now();
    let mut last_device_pong = last_viewer_pong;
    loop {
        tokio::select! {
            incoming = viewer.recv() => match incoming {
                Some(Ok(Message::Binary(data))) => {
                    if !send(&mut device, Message::Binary(data)).await { break; }
                }
                Some(Ok(Message::Pong(_))) => last_viewer_pong = tokio::time::Instant::now(),
                Some(Ok(Message::Ping(_))) => {},
                _ => break,
            },
            incoming = device.recv() => match incoming {
                Some(Ok(Message::Binary(data))) => {
                    if !send(&mut viewer, Message::Binary(data)).await { break; }
                }
                Some(Ok(Message::Pong(_))) => last_device_pong = tokio::time::Instant::now(),
                Some(Ok(Message::Ping(_))) => {},
                _ => break,
            },
            _ = heartbeat.tick() => {
                if last_viewer_pong.elapsed() >= PONG_TIMEOUT || last_device_pong.elapsed() >= PONG_TIMEOUT
                    || !send(&mut viewer, Message::Ping(axum::body::Bytes::new())).await
                    || !send(&mut device, Message::Ping(axum::body::Bytes::new())).await
                {
                    break;
                }
            },
        }
    }
}
