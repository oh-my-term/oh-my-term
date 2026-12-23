//! Pool only fully admitted desktop device sockets. Each window keeps its own
//! E2E state. Never rewrite an authenticated header or broadcast a payload.
use super::{Outbound, ProxyEvents, ProxyUrl};
use omt_common::{
    models::DirectDevice,
    proto::{decode_frame, is_device_control_sid},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::sync::mpsc;

#[derive(PartialEq, Eq)]
pub(super) struct Route {
    pub owner: String,
    pub profile: String,
    pub generation: u64,
    pub url: String,
    pub protocols_hash: [u8; 32],
    pub proxy: Option<ProxyUrl>,
    pub direct: Option<DirectDevice>,
    pub endpoint: Option<String>,
    pub p2p: bool,
}

enum Event {
    Open,
    Path(String),
    Frame(Vec<u8>),
    Refresh,
    Error(String),
    Close(u16, String),
}

struct Peer {
    tx: mpsc::Sender<Event>,
    sids: HashSet<String>,
}

#[derive(Default)]
struct State {
    open: bool,
    closed: bool,
    path: Option<String>,
    peers: HashMap<String, Peer>,
}

struct Socket {
    route: Route,
    out: mpsc::UnboundedSender<Outbound>,
    state: Arc<Mutex<State>>,
}

pub(super) struct Member {
    socket: Arc<Socket>,
    key: String,
    inbox: mpsc::Receiver<Event>,
    close: Option<Outbound>,
}

pub(super) struct Events(Arc<Mutex<State>>);

static SOCKETS: OnceLock<Mutex<Vec<Weak<Socket>>>> = OnceLock::new();

pub(super) fn reserve(key: &str, sid: &str) -> bool {
    SOCKETS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .iter()
        .filter_map(Weak::upgrade)
        .any(|sock| sock.claim(key, sid))
}

pub(super) fn join(
    route: Route,
    key: &str,
) -> (Member, Option<(Events, mpsc::UnboundedReceiver<Outbound>)>) {
    let mut list = SOCKETS.get_or_init(Default::default).lock().unwrap();
    list.retain(|s| s.strong_count() != 0);

    let (tx, inbox) = mpsc::channel(256);
    let peer = Peer {
        tx,
        sids: HashSet::new(),
    };
    for socket in list.iter().filter_map(Weak::upgrade) {
        if socket.route != route {
            continue;
        }
        let mut s = socket.state.lock().unwrap();
        if s.closed || s.peers.contains_key(key) {
            continue;
        }
        if let Some(path) = &s.path {
            let _ = peer.tx.try_send(Event::Path(path.clone()));
        }
        if s.open {
            let _ = peer.tx.try_send(Event::Open);
        }
        s.peers.insert(key.into(), peer);
        drop(s);
        return (
            Member {
                socket,
                key: key.into(),
                inbox,
                close: None,
            },
            None,
        );
    }
    let (out, rx) = mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(State::default()));
    state.lock().unwrap().peers.insert(key.into(), peer);
    let socket = Arc::new(Socket {
        route,
        out,
        state: state.clone(),
    });
    list.push(Arc::downgrade(&socket));
    let start = Some((Events(state), rx));
    (
        Member {
            socket,
            key: key.into(),
            inbox,
            close: None,
        },
        start,
    )
}

impl Drop for Member {
    fn drop(&mut self) {
        let mut s = self.socket.state.lock().unwrap();
        s.peers.remove(&self.key);
        if s.peers.is_empty() {
            s.closed = true;
            let _ = self
                .socket
                .out
                .send(self.close.take().unwrap_or_else(|| Outbound::Close {
                    code: 1000,
                    reason: String::new(),
                }));
        }
    }
}

impl Socket {
    fn claim(&self, key: &str, sid: &str) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.closed || sid.is_empty() {
            return false;
        }
        let Some(peer) = s.peers.get(key) else {
            return false;
        };
        if peer.sids.contains(sid) {
            return true;
        }
        if s.peers.values().any(|p| p.sids.contains(sid)) {
            return false;
        }
        s.peers.get_mut(key).unwrap().sids.insert(sid.to_owned());
        true
    }
}
impl Member {
    pub(super) async fn run(
        &mut self,
        events: &dyn ProxyEvents,
        id: &str,
        mut rx: mpsc::UnboundedReceiver<Outbound>,
        refresh: impl Fn(),
    ) {
        loop {
            tokio::select! {
                item = self.inbox.recv() => match item {
                    Some(Event::Open) => events.proxy_open(id),
                    Some(Event::Path(path)) => events.proxy_path(id, &path),
                    Some(Event::Error(err)) => events.proxy_error(id, &err),
                    Some(Event::Frame(bytes)) => events.proxy_message(id, &bytes, true),
                    Some(Event::Refresh) => refresh(),
                    Some(Event::Close(code, reason)) => return events.proxy_close(id, code, &reason),
                    None => return events.proxy_close(id, 1006, "shared device disconnected"),
                },
                command = rx.recv() => match command {
                    Some(Outbound::Close { code, reason }) => {
                        // Only the last member closing can report a physical path failure.
                        if code == 4003 && reason == "relay path recovery" {
                            self.close = Some(Outbound::Close { code, reason: reason.clone() });
                        }
                        return events.proxy_close(id, code, &reason);
                    }
                    Some(Outbound::Binary(data)) => {
                        let Ok((header, _)) = decode_frame(&data) else {
                            return events.proxy_close(id, 1002, "invalid device frame");
                        };
                        if !self.socket.claim(&self.key, &header.sid) {
                            return events.proxy_close(id, 1008, "session route unavailable");
                        }
                        if self.socket.out.send(Outbound::Binary(data)).is_err() {
                            return events.proxy_close(id, 1006, "shared device disconnected");
                        }
                    }
                    _ => return events.proxy_close(id, 1002, "expected binary device frame"),
                }
            }
        }
    }
}

impl Events {
    fn update(&self, update: impl FnOnce(&mut State), event: impl Fn() -> Event) {
        let mut s = self.0.lock().unwrap();
        update(&mut s);
        s.peers.retain(|_, p| p.tx.try_send(event()).is_ok());
    }
}

impl ProxyEvents for Events {
    fn proxy_open(&self, _: &str) {
        self.update(|s| s.open = true, || Event::Open)
    }
    fn proxy_path(&self, _: &str, path: &str) {
        self.update(|s| s.path = Some(path.into()), || Event::Path(path.into()))
    }
    fn proxy_close(&self, _: &str, code: u16, reason: &str) {
        self.update(|s| s.closed = true, || Event::Close(code, reason.into()))
    }
    fn proxy_error(&self, _: &str, error: &str) {
        self.update(|_| {}, || Event::Error(error.into()))
    }
    fn proxy_message(&self, _: &str, data: &[u8], binary: bool) {
        if !binary {
            return;
        }
        let Ok((h, _)) = decode_frame(data) else {
            return;
        };
        // Older holders push only to their first catalog subscriber. Other
        // viewers re-read on their own authenticated channel, even if it left.
        let push = is_device_control_sid(&h.sid) && h.req_id == "__push__";
        self.0.lock().unwrap().peers.retain(|_, p| {
            if p.sids.contains(&h.sid) {
                p.tx.try_send(Event::Frame(data.to_vec())).is_ok()
            } else if push {
                p.tx.try_send(Event::Refresh).is_ok()
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_proxy::driver::Dial;
    use futures_util::{SinkExt, StreamExt};
    use omt_common::proto::{encode_frame, Header};
    use tokio_tungstenite::tungstenite::Message;

    fn route(url: &str) -> Route {
        Route {
            owner: "owner".into(),
            profile: "target".into(),
            generation: 1,
            url: url.into(),
            protocols_hash: [1; 32],
            proxy: None,
            direct: None,
            endpoint: None,
            p2p: false,
        }
    }
    fn frame(sid: &str, req: &str) -> Vec<u8> {
        encode_frame(
            &Header {
                sid: sid.into(),
                req_id: req.into(),
                ..Default::default()
            },
            b"opaque",
        )
        .unwrap()
    }

    #[test]
    fn separate_credentials_accounts_and_generations() {
        let url = "wss://example.test/ws/device/id";
        let (a, driver) = join(route(url), "alpha");
        assert!(driver.is_some());
        for different in [
            Route {
                profile: "other".into(),
                ..route(url)
            },
            Route {
                owner: "other".into(),
                ..route(url)
            },
            Route {
                generation: 2,
                ..route(url)
            },
            Route {
                protocols_hash: [2; 32],
                ..route(url)
            },
            Route {
                p2p: true,
                ..route(url)
            },
        ] {
            let (_b, new) = join(different, "beta");
            assert!(new.is_some());
        }
        let (mut b, new) = join(route(url), "beta");
        assert!(new.is_none());
        let (events, _rx) = driver.unwrap();
        assert!(reserve("alpha", "@device/first"));
        events.proxy_message("", &frame("@device/first", "__push__"), true);
        assert!(matches!(b.inbox.try_recv(), Ok(Event::Refresh)));
        drop(a);
        events.proxy_message("", &frame("@device/first", "__push__"), true);
        assert!(matches!(b.inbox.try_recv(), Ok(Event::Refresh)));
        events.proxy_close("", 1006, "offline");
        assert!(matches!(b.inbox.try_recv(), Ok(Event::Close(1006, _))));
        assert!(join(route(url), "gamma").1.is_some());
    }

    #[tokio::test]
    async fn two_windows_one_upgrade_and_last_close() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/ws/device", listener.local_addr().unwrap());
            let (mut a, start) = join(route(&url), "one");
            let (events, rx) = start.unwrap();
            let dial = Dial::prepare(&url, &[], None, |_, _| Ok(None)).unwrap();
            let task =
                tokio::spawn(
                    async move { dial.run(&events, "device", rx, None, None, false).await },
                );
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            assert!(matches!(a.inbox.recv().await, Some(Event::Open)));
            let (mut b, start) = join(route(&url), "two");
            assert!(start.is_none());
            assert!(matches!(b.inbox.recv().await, Some(Event::Open)));
            assert!(reserve("one", "sid1"));
            assert!(!reserve("two", "sid1"));
            assert!(reserve("two", "sid2"));
            ws.send(Message::Binary(frame("sid1", "").into()))
                .await
                .unwrap();
            assert!(
                matches!(a.inbox.recv().await,Some(Event::Frame(data)) if data==frame("sid1",""))
            );
            assert!(b.inbox.try_recv().is_err());
            drop(a);
            ws.send(Message::Binary(frame("sid2", "").into()))
                .await
                .unwrap();
            assert!(
                matches!(b.inbox.recv().await,Some(Event::Frame(data)) if data==frame("sid2",""))
            );
            // Exercise the same outbound route used by a live WebView.
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(Outbound::Binary(frame("sid2", "request"))).unwrap();
            tx.send(Outbound::Close {
                code: 4003,
                reason: "relay path recovery".into(),
            })
            .unwrap();
            let sink = Events(Default::default());
            b.run(&sink, "two", rx, || {}).await;
            assert_eq!(
                ws.next().await.unwrap().unwrap().into_data(),
                frame("sid2", "request")
            );
            drop(b);
            assert!(matches!(ws.next().await, Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code) == 4003));
            task.await.unwrap();
        })
        .await
        .unwrap();
    }
}
