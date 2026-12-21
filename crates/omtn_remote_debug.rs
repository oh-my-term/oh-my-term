// The native shell relays encrypted packets between the current page and
// the operator. The page keeps the authorization secret and the command ACL.
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rand_core::{OsRng, RngCore};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::Manager;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::{header, HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};

const TTL: Duration = Duration::from_secs(600);
const MAX_LIFETIME: Duration = Duration::from_secs(7200);
const MAX_PACKET: usize = 4 * 1024 * 1024;

struct Session {
    code: String,
    created: Instant,
    deadline: watch::Sender<Option<Instant>>,
    closed: watch::Receiver<bool>,
    packets: mpsc::Sender<Vec<u8>>,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum PageEvent {
    Packet { bytes: Vec<u8> },
    Closed,
}

#[derive(Serialize)]
pub(crate) struct Started {
    code: String,
    address: String,
    ttl_seconds: u64,
}

fn local_workspace(window: &tauri::WebviewWindow) -> bool {
    window.url().is_ok_and(|url| {
        let local = matches!(
            (url.scheme(), url.host_str()),
            ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
        );
        local && url.path() == "/terminal.html"
    })
}

fn new_code() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    let alphabet = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    bytes
        .iter()
        .map(|byte| alphabet[(byte & 31) as usize] as char)
        .collect()
}

#[tauri::command]
pub(crate) async fn remote_debug_direct_start(
    window: tauri::WebviewWindow,
    ip: IpAddr,
    port: u16,
    on_event: Channel<PageEvent>,
) -> Result<Started, String> {
    if !local_workspace(&window) {
        return Err("remote debug requires the local workspace".into());
    }
    if ip.is_unspecified() || ip.is_multicast() || port == 0 {
        return Err("enter a specific local IP address and a nonzero port".into());
    }
    let address = SocketAddr::new(ip, port);
    // Approval is bound to this address and this window. Recheck after
    // the dialog, since it may close or navigate while the user decides.
    if !ip.is_loopback() {
        use crate::confirm_dialog::{confirm, system_prefers_chinese, DialogConfirm};
        let approval = if system_prefers_chinese() {
            DialogConfirm::zh(
                "允许 Remote Debug 监听网络地址",
                format!("将在 {address} 监听。持有本次授权码的人可调试当前工作台。"),
            )
        } else {
            DialogConfirm::en("Allow Remote Debug on a network address",
                format!("Listen on {address}. The holder of this session's code can debug this workspace."))
        };
        if !confirm(window.app_handle(), approval).await? || !local_workspace(&window) {
            return Err("remote debug listener was not approved".into());
        }
    }
    static START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _start = START.lock().await;
    let label = window.label().to_owned();
    if let Some(closed) = request_stop(&label, None) {
        wait_closed(closed).await;
    }
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen on {address}: {error}"))?;
    let code = new_code();
    let created = Instant::now();
    let (deadline, expiry) = watch::channel(Some(created + TTL));
    let (packets, incoming) = mpsc::channel(4);
    let (done, closed) = watch::channel(false);
    {
        let mut active = sessions().lock().unwrap();
        if active.contains_key(&label) {
            return Err("stop the current Remote Debug session first".into());
        }
        active.insert(
            label.clone(),
            Session {
                code: code.clone(),
                created,
                deadline,
                closed,
                packets,
            },
        );
    }
    let id = code.clone();
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            request_stop(&label, Some(&id));
        }
    });
    let label = window.label().to_owned();
    let id = code.clone();
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            _ = expired(expiry) => {}
            _ = serve(listener, &id, &on_event, incoming) => {}
        }
        let mut active = sessions().lock().unwrap();
        if active.get(&label).is_some_and(|session| session.code == id) {
            active.remove(&label);
        }
        let _ = done.send(true);
        let _ = on_event.send(PageEvent::Closed);
    });
    Ok(Started {
        code,
        address: format!("http://{address}"),
        ttl_seconds: TTL.as_secs(),
    })
}

fn request_stop(label: &str, code: Option<&str>) -> Option<watch::Receiver<bool>> {
    let active = sessions().lock().unwrap();
    let session = active
        .get(label)
        .filter(|session| code.is_none_or(|id| session.code == id))?;
    let _ = session.deadline.send(None);
    Some(session.closed.clone())
}

async fn wait_closed(mut closed: watch::Receiver<bool>) {
    let _ = closed.wait_for(|value| *value).await;
}

pub(crate) fn page_replaced(label: &str) {
    request_stop(label, None);
}

#[tauri::command]
pub(crate) async fn remote_debug_direct_stop(window: tauri::WebviewWindow, code: String) {
    if let Some(closed) = request_stop(window.label(), Some(&code)) {
        wait_closed(closed).await;
    }
}

#[tauri::command]
pub(crate) fn remote_debug_direct_extend(
    window: tauri::WebviewWindow,
    code: String,
) -> Result<u64, String> {
    let active = sessions().lock().unwrap();
    let session = active
        .get(window.label())
        .filter(|session| session.code == code)
        .ok_or("debug session expired")?;
    let deadline = (*session.deadline.borrow())
        .filter(|until| *until > Instant::now())
        .ok_or("debug session expired")?;
    let renewed = (deadline + TTL).min(session.created + MAX_LIFETIME);
    session
        .deadline
        .send(Some(renewed))
        .map_err(|_| "debug session expired")?;
    Ok(renewed.saturating_duration_since(Instant::now()).as_secs())
}

#[tauri::command]
pub(crate) fn remote_debug_direct_send(
    window: tauri::WebviewWindow,
    code: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    if bytes.len() > MAX_PACKET {
        return Err("remote debug packet exceeds the limit".into());
    }
    let active = sessions().lock().unwrap();
    let session = active
        .get(window.label())
        .filter(|session| session.code == code)
        .ok_or("debug session expired")?;
    session
        .packets
        .try_send(bytes)
        .map_err(|error| error.to_string())
}

async fn expired(mut expiry: watch::Receiver<Option<Instant>>) {
    loop {
        let Some(deadline) = *expiry.borrow_and_update() else {
            return;
        };
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return,
            changed = expiry.changed() => if changed.is_err() { return },
        }
    }
}

async fn serve(
    listener: TcpListener,
    code: &str,
    events: &Channel<PageEvent>,
    mut packets: mpsc::Receiver<Vec<u8>>,
) {
    let operator = format!("omt-rd-operator.{code}");
    while let Ok((stream, _)) = listener.accept().await {
        let socket =
            tokio::time::timeout(Duration::from_secs(3), accept_operator(stream, &operator)).await;
        let Ok(Ok(mut socket)) = socket else { continue };
        while packets.try_recv().is_ok() {}
        loop {
            tokio::select! {
                inbound = socket.next() => match inbound {
                    Some(Ok(Message::Binary(data))) => {
                        if events.send(PageEvent::Packet { bytes: data.to_vec() }).is_err() { return; }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                },
                outgoing = packets.recv() => {
                    let Some(bytes) = outgoing else { return };
                    if !tokio::time::timeout(Duration::from_secs(3), socket.send(Message::Binary(bytes.into())))
                        .await.is_ok_and(|sent| sent.is_ok()) { break; }
                }
            }
        }
    }
}

#[allow(clippy::result_large_err)]
async fn accept_operator(
    stream: TcpStream,
    operator: &str,
) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>, tokio_tungstenite::tungstenite::Error> {
    tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        |req: &Request, mut reply: Response| {
            let mut protocols = req
                .headers()
                .get(header::SEC_WEBSOCKET_PROTOCOL)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .split(',')
                .map(str::trim);
            let valid = req.uri().path() == "/ws/remote-debug/operator"
                && req.uri().query().is_none()
                && protocols.next() == Some("omt")
                && protocols.next() == Some(operator)
                && protocols.next().is_none();
            if !valid {
                return Err(tokio_tungstenite::tungstenite::http::Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .body(None)
                    .expect("literal HTTP response"));
            }
            reply.headers_mut().insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static("omt"),
            );
            Ok(reply)
        },
        Some(
            WebSocketConfig::default()
                .max_message_size(Some(MAX_PACKET))
                .max_frame_size(Some(MAX_PACKET)),
        ),
    )
    .await
}
