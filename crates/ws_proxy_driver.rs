//! The native connection owns all network tasks. Every failure must close the
//! JS socket exactly once so the reconnect loop can make progress.

use crate::omtn_workspace as workspace;
use base64::Engine as _;
use futures_util::{SinkExt, Stream, StreamExt};
use omt_common::models::{DirectDevice, TailscaleEndpoint};
use omt_common::proxy_tunnels::{tunnel_stream, ProxyUrl};
use omt_p2p::derp::{
    connect_derp_tunnel_with_setup, derp_upgrade_url, DerpTunnel, DerpTunnelHealth,
    DerpTunnelOptions,
};
use omta_updater::http::EgressProxy;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, Role};
use tokio_tungstenite::WebSocketStream;

pub(super) const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WS_NETWORK_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
// omts pings every 30 seconds. Only inbound traffic renews the deadline.
const WS_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Commands sent from JS `send()` / `close()` to the per-connection driver.
pub(crate) enum Outbound {
    Text(String),
    Binary(Vec<u8>),
    Close { code: u16, reason: String },
}

/// Lifecycle events the driver emits. `tauri::AppHandle` implements this by
/// emitting `ws-proxy:<id>:open|message|close|error` to the webview; tests
/// implement it with a collector so the timeout logic is testable without a
/// running shell.
pub(crate) trait ProxyEvents: Send + Sync {
    fn proxy_open(&self, id: &str);
    fn proxy_path(&self, id: &str, path: &str);
    fn proxy_message(&self, id: &str, data: &[u8], binary: bool);
    fn proxy_close(&self, id: &str, code: u16, reason: &str);
    fn proxy_error(&self, id: &str, error: &str);
}

#[derive(serde::Serialize, Clone)]
struct MessageEvent {
    #[serde(rename = "dataB64")]
    data_b64: String,
    binary: bool,
}

#[derive(serde::Serialize, Clone)]
struct CloseEvent {
    code: u16,
    reason: String,
}

#[derive(serde::Serialize, Clone)]
struct ErrorEvent {
    error: String,
}

impl ProxyEvents for tauri::AppHandle {
    fn proxy_path(&self, id: &str, path: &str) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("ws-proxy:{id}:path"),
            serde_json::json!({ "path": path }),
        );
    }

    fn proxy_open(&self, id: &str) {
        use tauri::Emitter;
        let _ = self.emit(&format!("ws-proxy:{id}:open"), serde_json::json!({}));
    }

    fn proxy_message(&self, id: &str, data: &[u8], binary: bool) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("ws-proxy:{id}:message"),
            MessageEvent {
                data_b64: b64_encode(data),
                binary,
            },
        );
    }

    fn proxy_close(&self, id: &str, code: u16, reason: &str) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("ws-proxy:{id}:close"),
            CloseEvent {
                code,
                reason: reason.to_string(),
            },
        );
    }

    fn proxy_error(&self, id: &str, error: &str) {
        use tauri::Emitter;
        let _ = self.emit(
            &format!("ws-proxy:{id}:error"),
            ErrorEvent {
                error: error.to_string(),
            },
        );
    }
}

pub(crate) fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(s.as_bytes())
        .map_err(|e| format!("b64: {e}"))
}

type ProxyStream = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(super) struct Dial {
    pub(super) request: tokio_tungstenite::tungstenite::handshake::client::Request,
    proxy: Option<ProxyUrl>,
    connector: Option<tokio_tungstenite::Connector>,
}

impl Dial {
    pub(super) fn prepare(
        url: &str,
        protocols: &[String],
        connector: Option<tokio_tungstenite::Connector>,
        resolve: impl FnOnce(&str, u16) -> Result<Option<ProxyUrl>, String>,
    ) -> Result<Self, String> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = url
            .into_client_request()
            .map_err(|e| format!("req build: {e}"))?;
        if !protocols.is_empty() {
            let value = protocols
                .join(", ")
                .parse()
                .map_err(|e| format!("bad subprotocols: {e}"))?;
            request
                .headers_mut()
                .insert("Sec-WebSocket-Protocol", value);
        }
        let uri = request.uri();
        let proxy = resolve(uri.host().unwrap_or_default(), port(uri))?;
        Ok(Self {
            request,
            proxy,
            connector,
        })
    }

    async fn connect(self) -> Result<Route, String> {
        let socket = if let Some(proxy) = self.proxy {
            let uri = self.request.uri();
            let stream = tunnel_stream(
                &proxy,
                uri.host().unwrap_or_default(),
                port(uri),
                WS_CONNECT_TIMEOUT,
            )
            .await?;
            tokio_tungstenite::client_async_tls_with_config(
                self.request,
                stream,
                None,
                self.connector,
            )
            .await
        } else {
            tokio_tungstenite::connect_async_tls_with_config(
                self.request,
                None,
                true,
                self.connector,
            )
            .await
        };
        socket
            .map(|(ws, _)| Route::Socket(Box::new(ws)))
            .map_err(|e| e.to_string())
    }

    pub(super) async fn run(
        self,
        events: &dyn ProxyEvents,
        id: &str,
        rx: UnboundedReceiver<Outbound>,
        device: Option<DirectDevice>,
        account: Option<RelayAccount>,
        p2p_enabled: bool,
    ) {
        let network = device.and_then(|d| {
            let direct = d.has_direct_address();
            d.tailscale.map(|endpoint| (direct, endpoint))
        });
        let timeout = if network.is_some() {
            WS_NETWORK_CONNECT_TIMEOUT
        } else {
            WS_CONNECT_TIMEOUT
        };
        let connect = async {
            let Some((direct, endpoint)) = network else {
                return self.connect().await;
            };
            let relay = connect_relay(endpoint, account.as_ref(), p2p_enabled);
            if direct {
                prefer_direct(self.connect(), relay).await
            } else {
                relay.await
            }
        };
        let mut rx = commands(rx);
        let mut queued = Vec::new();
        let route = {
            let dial = connect_transport_with_timeout(events, id, timeout, connect);
            tokio::pin!(dial);
            loop {
                tokio::select! {
                    biased;
                    command = rx.next() => match command {
                        Some(Outbound::Close { code, reason }) => return events.proxy_close(id, code, &reason),
                        None => return events.proxy_close(id, 1000, ""),
                        Some(frame) => queued.push(frame),
                    },
                    route = &mut dial => break route,
                }
            }
        };
        let Some(route) = route else { return };
        let rx = futures_util::stream::iter(queued).chain(rx);
        match route {
            Route::Socket(ws) => {
                events.proxy_open(id);
                drive_ws(events, id, *ws, rx).await;
            }
            Route::Relay(tunnel, registered, public_key) => {
                let relay_health = tunnel.health_handle();
                let mut paths = tunnel.path_rx;
                let ws = WebSocketStream::from_raw_socket(tunnel.stream, Role::Client, None).await;
                events.proxy_path(id, paths.borrow_and_update().label());
                events.proxy_open(id);
                let updates = async {
                    while paths.changed().await.is_ok() {
                        events.proxy_path(id, paths.borrow_and_update().label());
                    }
                };
                let renewal = async {
                    if let (Some(account), Some(base)) = (account, registered) {
                        loop {
                            tokio::time::sleep(Duration::from_secs(8 * 3600)).await;
                            account.register(&base, &public_key).await;
                        }
                    }
                };
                // Both observers belong to this connection, including cancellation during removal.
                let session = drive_ws_with_health(events, id, ws, rx, Some(relay_health));
                tokio::pin!(session);
                tokio::select! {
                    () = &mut session => {},
                    _ = async { tokio::join!(updates, renewal) } => session.await,
                }
            }
        }
    }
}

fn port(uri: &tokio_tungstenite::tungstenite::http::Uri) -> u16 {
    uri.port_u16()
        .unwrap_or(if uri.scheme_str() == Some("wss") {
            443
        } else {
            80
        })
}

enum Route {
    Socket(Box<ProxyStream>),
    Relay(DerpTunnel, Option<String>, [u8; 32]),
}

const DIRECT_HEAD_START: Duration = Duration::from_millis(250);

async fn prefer_direct<T>(
    direct: impl Future<Output = Result<T, String>>,
    relay: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let failed = |d, r| format!("direct failed ({d}); DERP failed ({r})");
    tokio::pin!(direct, relay);
    match tokio::time::timeout(DIRECT_HEAD_START, &mut direct).await {
        Ok(Ok(socket)) => return Ok(socket),
        Ok(Err(d)) => return relay.await.map_err(|r| failed(d, r)),
        Err(_) => {}
    }
    tokio::select! {
        biased;
        result = &mut direct => match result {
            Ok(socket) => Ok(socket),
            Err(d) => relay.await.map_err(|r| failed(d, r)),
        },
        result = &mut relay => match result {
            Ok(tunnel) => Ok(tunnel),
            Err(r) => direct.await.map_err(|d| failed(d, r)),
        },
    }
}

pub(super) struct RelayAccount {
    pub root: String,
    pub token: String,
    pub egress: Box<dyn Fn() -> EgressProxy + Send + Sync>,
}

impl RelayAccount {
    async fn discover(&self, endpoint: &mut TailscaleEndpoint) -> Option<String> {
        let servers = &mut endpoint.derp_servers;
        if servers
            .iter()
            .any(|s| workspace::derp_node_base(&self.root, &s.url).is_some())
        {
            return None;
        }
        let (discovered, node) =
            workspace::fetch_derp_config(&self.root, &self.token, &(self.egress)())
                .await
                .ok()?;
        let mut known: std::collections::HashSet<_> = servers
            .iter()
            .filter_map(|s| derp_upgrade_url(&s.url).ok())
            .collect();
        for server in discovered {
            let Ok(url) = derp_upgrade_url(&server.url) else {
                continue;
            };
            if known.insert(url) {
                if servers.len() == omt_common::models::MAX_DERP_SERVERS {
                    continue;
                }
                servers.push(server);
            }
        }
        node
    }

    async fn register(&self, base: &str, key: &[u8; 32]) -> bool {
        let result = async {
            let client = workspace::account_client(&(self.egress)())?;
            workspace::register_derp_node(&self.root, base, &self.token, key, &client).await
        }.await;
        if let Err(error) = &result {
            tracing::debug!(%error, "DERP registration unavailable");
        }
        result.is_ok()
    }
}

async fn connect_relay(
    mut endpoint: TailscaleEndpoint,
    account: Option<&RelayAccount>,
    p2p_enabled: bool,
) -> Result<Route, String> {
    let discovered_node = match account {
        Some(account) => account.discover(&mut endpoint).await,
        None => None,
    };
    let disabled =
        std::env::var("OMT_DISABLE_P2P").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let options = DerpTunnelOptions {
        p2p_enabled: p2p_enabled && !disabled,
        derp_tokens_by_origin: workspace::read_local_derp_tokens_by_origin(),
        ..Default::default()
    };
    let setup = |server: &omt_common::models::DerpServerSpec, public_key| {
        let base = account.map(|account| {
            // A fixed device endpoint can reach the same hub on a standalone
            // port or alias. Registration still goes to the trusted account API.
            workspace::derp_node_base(&account.root, &server.url)
                .unwrap_or_else(|| discovered_node.as_ref().unwrap_or(&account.root).clone())
        });
        async move {
            if let (Some(account), Some(base)) = (account, base) {
                if account.register(&base, &public_key).await {
                    return (Some(base), public_key);
                }
            }
            (None, public_key)
        }
    };
    connect_derp_tunnel_with_setup(&endpoint, options, setup)
        .await
        .map(|(t, (registered, key))| Route::Relay(t, registered, key))
}

async fn connect_transport_with_timeout<T>(
    events: &dyn ProxyEvents,
    id: &str,
    timeout: Duration,
    connect: impl Future<Output = Result<T, String>>,
) -> Option<T> {
    let error = match tokio::time::timeout(timeout, connect).await {
        Ok(Ok(stream)) => return Some(stream),
        Ok(Err(error)) => error,
        Err(_) => format!("connect timed out after {timeout:?} (network path silent)"),
    };
    fail(events, id, &error);
    None
}

fn fail(events: &dyn ProxyEvents, id: &str, reason: &str) {
    tracing::warn!("ws_proxy[{id}]: {reason}");
    events.proxy_error(id, reason);
    events.proxy_close(id, 1006, reason);
}

fn commands(mut rx: UnboundedReceiver<Outbound>) -> impl Stream<Item = Outbound> + Unpin {
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

async fn drive_ws<S>(
    events: &dyn ProxyEvents,
    id: &str,
    ws: WebSocketStream<S>,
    rx: impl Stream<Item = Outbound> + Unpin,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    drive_ws_with_health(events, id, ws, rx, None).await
}

async fn drive_ws_with_health<S>(
    events: &dyn ProxyEvents,
    id: &str,
    mut ws: WebSocketStream<S>,
    mut rx: impl Stream<Item = Outbound> + Unpin,
    relay_health: Option<DerpTunnelHealth>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let idle = tokio::time::sleep(WS_READ_IDLE_TIMEOUT);
    tokio::pin!(idle);
    loop {
        let message = tokio::select! {
            () = &mut idle => {
                if let Some(health) = relay_health.as_ref() {
                    health.report_unresponsive();
                }
                return fail(events, id, "read idle timeout (half-open connection)");
            }
            inbound = ws.next() => {
                idle.as_mut().reset(tokio::time::Instant::now() + WS_READ_IDLE_TIMEOUT);
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        events.proxy_message(id, text.as_bytes(), false);
                        continue;
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        events.proxy_message(id, &bytes, true);
                        continue;
                    }
                    Some(Ok(Message::Ping(data))) => Message::Pong(data),
                    Some(Ok(Message::Pong(_) | Message::Frame(_))) => continue,
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = frame.map_or((1005, String::new()), |f| (f.code.into(), f.reason.to_string()));
                        let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws.flush()).await;
                        return events.proxy_close(id, code, &reason);
                    }
                    Some(Err(error)) => return fail(events, id, &error.to_string()),
                    None => return events.proxy_close(id, 1006, "stream ended"),
                }
            }
            outbound = rx.next() => match outbound {
                Some(Outbound::Text(t)) => Message::Text(t.into()),
                Some(Outbound::Binary(b)) => Message::Binary(b.into()),
                Some(Outbound::Close { code, reason }) => {
                    if code == 4003 && reason == "relay path recovery" {
                        if let Some(health) = &relay_health {
                            health.report_unresponsive();
                        }
                    }
                    let frame = CloseFrame { code: code.into(), reason: reason.clone().into() };
                    let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws.close(Some(frame))).await;
                    return events.proxy_close(id, code, &reason);
                }
                None => {
                    let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws.close(None)).await;
                    return events.proxy_close(id, 1000, "");
                }
            }
        };
        match tokio::time::timeout(WS_SEND_TIMEOUT, ws.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return fail(events, id, &format!("send: {error}")),
            Err(_) => {
                if let Some(health) = relay_health.as_ref() {
                    health.report_unresponsive();
                }
                return fail(
                    events,
                    id,
                    &format!("send timed out after {WS_SEND_TIMEOUT:?} (half-open socket)"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::duplex;
    use tokio::sync::mpsc;

    #[derive(Debug, Clone, PartialEq)]
    enum Captured {
        Open,
        Message { binary: bool },
        Close { code: u16, reason: String },
        Error(String),
    }

    #[derive(Default, Clone)]
    struct Collector(Arc<Mutex<Vec<Captured>>>);

    impl ProxyEvents for Collector {
        fn proxy_path(&self, _id: &str, _path: &str) {}
        fn proxy_open(&self, _id: &str) {
            self.0.lock().unwrap().push(Captured::Open);
        }
        fn proxy_message(&self, _id: &str, _data: &[u8], binary: bool) {
            self.0.lock().unwrap().push(Captured::Message { binary });
        }
        fn proxy_close(&self, _id: &str, code: u16, reason: &str) {
            self.0.lock().unwrap().push(Captured::Close {
                code,
                reason: reason.to_string(),
            });
        }
        fn proxy_error(&self, _id: &str, error: &str) {
            self.0
                .lock()
                .unwrap()
                .push(Captured::Error(error.to_string()));
        }
    }

    impl Collector {
        fn assert_failure(&self, expected: &str) {
            let events = self.0.lock().unwrap();
            assert!(
                matches!(events.as_slice(),
                [Captured::Error(error), Captured::Close { code: 1006, reason }]
                if error == reason && reason.contains(expected)),
                "{events:?}"
            );
        }
    }

    async fn client_stream(
        client_end: tokio::io::DuplexStream,
    ) -> WebSocketStream<tokio::io::DuplexStream> {
        // Full client handshake over the duplex so the server-side
        // `accept_async` actually completes (from_raw_socket would skip it).
        let req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
            "ws://test.local/",
        )
        .expect("build client handshake request");
        let (ws, _resp) = tokio_tungstenite::client_async(req, client_end)
            .await
            .expect("client handshake over duplex");
        ws
    }

    async fn server_stream(
        server_end: tokio::io::DuplexStream,
    ) -> WebSocketStream<tokio::io::DuplexStream> {
        tokio_tungstenite::accept_async(server_end)
            .await
            .expect("server handshake over duplex")
    }

    #[tokio::test(start_paused = true)]
    async fn only_start_the_relay_when_direct_is_slow_or_fails() {
        use std::future::{pending, ready};
        use tokio::time::Instant;
        let start = Instant::now();
        assert_eq!(
            prefer_direct(ready(Ok(1)), async { panic!("unnecessary registration") }).await,
            Ok(1)
        );
        assert_eq!(
            prefer_direct(ready(Err("refused".into())), ready(Ok(2))).await,
            Ok(2)
        );
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(prefer_direct(pending(), ready(Ok(2))).await, Ok(2));
        assert_eq!(start.elapsed(), Duration::from_millis(250));
    }

    #[tokio::test(start_paused = true)]
    async fn one_failure_cannot_cancel_the_other_path() {
        async fn after(ms: u64, result: Result<u8, String>) -> Result<u8, String> {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            result
        }
        let failed = || Err("offline".to_string());
        assert_eq!(
            prefer_direct(after(310, Ok(1)), after(10, failed())).await,
            Ok(1)
        );
        assert_eq!(
            prefer_direct(after(260, failed()), after(50, Ok(2))).await,
            Ok(2)
        );
        assert_eq!(
            prefer_direct(after(300, Ok(1)), after(50, Ok(2))).await,
            Ok(1)
        );
        assert_eq!(
            prefer_direct(after(310, failed()), after(10, failed())).await,
            Err("direct failed (offline); DERP failed (offline)".to_string())
        );
    }

    #[tokio::test]
    async fn real_direct_upgrade_enables_low_latency() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws/device", listener.local_addr().unwrap());
        let dial = Dial::prepare(&url, &[], None, |_, _| Ok(None)).unwrap();
        let server = async {
            let (tcp, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(tcp).await.unwrap()
        };
        let (result, _peer) = tokio::join!(dial.connect(), server);
        let Route::Socket(socket) = result.unwrap() else {
            panic!("unexpected relay")
        };
        assert!(socket.get_ref().get_ref().nodelay().unwrap());
    }

    async fn loopback_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(socket.read_u8().await.unwrap());
        }
        String::from_utf8(header).unwrap().to_ascii_lowercase()
    }

    async fn loopback_derp(
        mut socket: tokio::net::TcpStream,
        key: &omt_p2p::derp::DerpKeypair,
        expect_path: &str,
        registered: Option<&[u8]>,
    ) -> (tokio::net::TcpStream, [u8; 32]) {
        use omt_p2p::derp::{nacl_box_open, nacl_box_seal, DerpKeypair};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let upgrade = loopback_request(&mut socket).await;
        assert!(
            upgrade.starts_with(&format!("get {expect_path}/derp http/1.1\r\n")),
            "{upgrade}"
        );
        assert!(!upgrade.contains("authorization:"));
        let server = DerpKeypair::generate();
        socket.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: DERP\r\nConnection: Upgrade\r\n\r\n\x01\x00\x00\x00\x28DERP\xf0\x9f\x94\x91").await.unwrap();
        socket.write_all(server.public_bytes()).await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 2); // FrameClientInfo
        let mut client_info = vec![0; socket.read_u32().await.unwrap() as usize];
        socket.read_exact(&mut client_info).await.unwrap();
        let client_key: [u8; 32] = client_info[..32].try_into().unwrap();
        if let Some(registered) = registered {
            assert_eq!(client_key.as_slice(), registered);
        }
        let client_json = nacl_box_open(
            &client_info[56..],
            client_info[32..56].try_into().unwrap(),
            &client_key,
            server.secret_bytes(),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&client_json).unwrap()["version"],
            2
        );
        let nonce = [9; 24];
        let info = nacl_box_seal(b"{}", &nonce, &client_key, server.secret_bytes()).unwrap();
        socket.write_u8(3).await.unwrap(); // FrameServerInfo
        socket
            .write_u32((nonce.len() + info.len()) as u32)
            .await
            .unwrap();
        socket.write_all(&nonce).await.unwrap();
        socket.write_all(&info).await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 7); // FrameNotePreferred
        assert_eq!(socket.read_u32().await.unwrap(), 1);
        socket.read_u8().await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 4); // FrameSendPacket
        let mut open = vec![0; socket.read_u32().await.unwrap() as usize];
        socket.read_exact(&mut open).await.unwrap();
        assert_eq!(&open[..32], key.public_bytes());
        assert_eq!(&open[32..37], b"OMTD\x01");
        open[36] = 2; // OMTD OPEN_ACK, with the same stream ID.
        socket.write_u8(5).await.unwrap(); // FrameRecvPacket
        socket.write_u32(open.len() as u32).await.unwrap();
        socket.write_all(&open).await.unwrap();
        (socket, client_key)
    }

    #[tokio::test]
    async fn relay_uses_account_registration_for_a_fixed_alias() {
        use omt_common::models::DerpServerSpec;
        use omt_p2p::derp::DerpKeypair;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        for (discovery, relay_mount, registration_mount) in [
            (Some(true), "/legacy", Some("/account/n7")),
            (Some(false), "/legacy", Some("/account")),
            (None, "/account/n3", Some("/account/n3")),
            (None, "/legacy", None),
        ] {
            let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let standalone = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let advertised = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let relay = if relay_mount == "/account/n3" {
                &api
            } else {
                &standalone
            };
            let origin = format!("http://{}", api.local_addr().unwrap());
            let account = registration_mount.map(|_| RelayAccount {
                root: format!("{origin}/account"),
                token: "test-account-token".to_string(),
                egress: Box::new(|| EgressProxy::Direct),
            });
            let key = DerpKeypair::generate();
            let endpoint = TailscaleEndpoint {
                node_key: key.node_key_string(),
                derp_servers: vec![DerpServerSpec {
                    url: format!("http://{}{relay_mount}", relay.local_addr().unwrap()),
                    stun_port: Some(0),
                    ..DerpServerSpec::default_public()
                }],
                tailscale_ip: None,
            };
            let serve = async {
                if let Some(succeeds) = discovery {
                    let (mut socket, _) = api.accept().await.unwrap();
                    let request = loopback_request(&mut socket).await;
                    assert!(request.starts_with("get /account/api/v1/p2p/derp-config http/1.1\r\n"));
                    assert!(request.contains("authorization: bearer test-account-token\r\n"));
                    let (status, body) = if succeeds {
                        ("200 OK", serde_json::json!({
                            "enabled": true,
                            "node_base_url": format!("{origin}/account/n7"),
                            "servers": [{ "url": format!("http://{}/advertised", advertised.local_addr().unwrap()) }],
                        }).to_string())
                    } else {
                        ("503 Service Unavailable", "{}".to_string())
                    };
                    let reply = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
                let mut registered = None;
                if let Some(mount) = registration_mount {
                    let (mut socket, _) = api.accept().await.unwrap();
                    let request = loopback_request(&mut socket).await;
                    assert!(
                        request.starts_with(&format!(
                            "post {mount}/api/v1/p2p/derp-register http/1.1\r\n"
                        )),
                        "{request}"
                    );
                    assert!(request.contains("authorization: bearer test-account-token\r\n"));
                    let length = request
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap();
                    let mut body = vec![0; length.parse().unwrap()];
                    socket.read_exact(&mut body).await.unwrap();
                    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    registered = Some(b64_decode(body["node_key_b64"].as_str().unwrap()).unwrap());
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}",
                        )
                        .await
                        .unwrap();
                }
                let (socket, _) = relay.accept().await.unwrap();
                loopback_derp(socket, &key, relay_mount, registered.as_deref()).await
            };
            let (route, (_peer, handshake_key)) =
                tokio::time::timeout(Duration::from_secs(3), async {
                    tokio::join!(connect_relay(endpoint, account.as_ref(), false), serve)
                })
                .await
                .expect("fixed relay did not complete its handshake");
            let Route::Relay(_, registered, renewal_key) = route.unwrap() else {
                panic!("expected DERP relay route");
            };
            assert_eq!(
                registered,
                registration_mount.map(|mount| format!("{origin}{mount}"))
            );
            assert_eq!(renewal_key, handshake_key);
        }
    }

    #[tokio::test]
    async fn cancel_during_upgrade_closes_the_pending_tcp_connection() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws/device", listener.local_addr().unwrap());
        let dial = Dial::prepare(&url, &[], None, |_, _| Ok(None)).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let events = Collector::default();
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 1024];
            assert_ne!(socket.read(&mut buf).await.unwrap(), 0);
            tx.send(Outbound::Text("queued".into())).unwrap();
            tx.send(Outbound::Close {
                code: 1001,
                reason: "leaving".into(),
            })
            .unwrap();
            socket.read_to_end(&mut Vec::new()).await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(dial.run(&events, "cancel", rx, None, None, false), server);
        })
        .await
        .unwrap();
        assert_eq!(
            *events.0.lock().unwrap(),
            [Captured::Close {
                code: 1001,
                reason: "leaving".into()
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pending_connect_emits_close_within_timeout() {
        let events = Collector::default();
        let never = std::future::pending::<Result<(), String>>();
        let out =
            connect_transport_with_timeout(&events, "t-conn", WS_CONNECT_TIMEOUT, never).await;
        assert!(out.is_none());
        events.assert_failure("connect timed out");
    }

    #[tokio::test(start_paused = true)]
    async fn silent_peer_emits_single_close_after_read_idle() {
        let (client, server) = duplex(1024);
        let (ws, _silent) = tokio::join!(client_stream(client), server_stream(server));
        let (_tx, rx) = mpsc::unbounded_channel();
        let events = Collector::default();
        tokio::time::timeout(
            WS_READ_IDLE_TIMEOUT + Duration::from_secs(1),
            drive_ws(&events, "idle", ws, commands(rx)),
        )
        .await
        .unwrap();
        events.assert_failure("read idle");
    }

    #[tokio::test(start_paused = true)]
    async fn wedged_send_times_out_and_emits_close() {
        let (client, server) = duplex(64);
        let (ws, _silent) = tokio::join!(client_stream(client), server_stream(server));
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(Outbound::Binary(vec![0; 4096])).unwrap();
        let events = Collector::default();
        tokio::time::timeout(
            WS_SEND_TIMEOUT + Duration::from_secs(1),
            drive_ws(&events, "send", ws, commands(rx)),
        )
        .await
        .unwrap();
        events.assert_failure("send timed out");
    }

    #[tokio::test(start_paused = true)]
    async fn peer_message_then_single_close() {
        let (client, server) = duplex(1024);
        let (ws, mut peer) = tokio::join!(client_stream(client), server_stream(server));
        peer.send(Message::Binary(vec![1, 2, 3].into()))
            .await
            .unwrap();
        peer.close(Some(CloseFrame {
            code: 1000.into(),
            reason: "done".into(),
        }))
        .await
        .unwrap();
        let (_tx, rx) = mpsc::unbounded_channel();
        let events = Collector::default();
        drive_ws(&events, "peer", ws, commands(rx)).await;
        assert_eq!(
            *events.0.lock().unwrap(),
            [
                Captured::Message { binary: true },
                Captured::Close {
                    code: 1000,
                    reason: "done".into()
                }
            ]
        );
    }

    fn admitted() -> (super::super::ws_proxy_pending::Control, super::super::ws_proxy_pending::Input) {
        use super::super::ws_proxy_pending::Opening;
        let registry = Mutex::new(std::collections::HashMap::new());
        let opening = Opening::reserve(&registry, "id", "id", |tx| tx).unwrap();
        let input = opening.admit(|_| Ok(())).unwrap();
        let control = registry.into_inner().unwrap().remove("id").unwrap();
        (control, input)
    }

    #[tokio::test(start_paused = true)]
    async fn revocation_interrupts_a_blocked_write_and_discards_the_queue() {
        use tokio::io::AsyncReadExt;
        let (client, server) = duplex(64);
        let (ws, mut peer) = tokio::join!(client_stream(client), server_stream(server));
        let (mut control, input) = admitted();
        control.send(Outbound::Binary(vec![7; 4096])).unwrap();
        control.send(Outbound::Text("queued".into())).unwrap();
        let events = Collector::default();
        let run = input.run(&events, "id", |rx| drive_ws(&events, "id", ws, commands(rx)));
        let revoke = async {
            assert_eq!(peer.get_mut().read_u8().await.unwrap(), 0x82);
            control.revoke("profile closed");
            control.revoke("window closed");
            assert!(control.send(Outbound::Text("late".into())).is_err());
        };
        tokio::time::timeout(Duration::from_millis(100), async {
            tokio::join!(run, revoke);
        }).await.expect("revocation waited for the write timeout");
        let mut remaining = Vec::new();
        peer.get_mut().read_to_end(&mut remaining).await.unwrap();
        assert!(remaining.len() < 4096);
        assert_eq!(
            *events.0.lock().unwrap(),
            [Captured::Close { code: 1001, reason: "profile closed".into() }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn outbound_close_reaches_peer_once() {
        let (client, server) = duplex(1024);
        let (ws, mut peer) = tokio::join!(client_stream(client), server_stream(server));
        let (tx, input) = admitted();
        tx.send(Outbound::Text("before close".into())).unwrap();
        tx.send(Outbound::Close {
            code: 1000,
            reason: "bye".into(),
        })
        .unwrap();
        let events = Collector::default();
        input.run(&events, "out", |rx| drive_ws(&events, "out", ws, commands(rx))).await;
        assert_eq!(peer.next().await.unwrap().unwrap(), Message::Text("before close".into()));
        assert_eq!(
            peer.next().await.unwrap().unwrap(),
            Message::Close(Some(CloseFrame {
                code: 1000.into(),
                reason: "bye".into()
            }))
        );
        assert_eq!(
            *events.0.lock().unwrap(),
            [Captured::Close {
                code: 1000,
                reason: "bye".into()
            }]
        );
    }
}
