//! ACP and the device catalog share the PTY holder's lifetime. Each authenticated
//! IPC connection gets a private output queue, never the PTY broadcast path.
use crate::{acp::AcpManager, cmd_terminal::CatalogSlotLimiter, device_catalog::Catalog};
use omtc_lib::{
    holder::{HolderMessage, SessionPeer, SessionService},
    ws::TerminalMessage,
};
use std::sync::{Arc, OnceLock};
use tokio::{runtime::Handle, sync::mpsc};
use tokio_util::sync::CancellationToken;

pub struct Sessions {
    pending: std::sync::Mutex<std::collections::HashSet<String>>,
    runtime: Handle,
    catalog: OnceLock<Result<Arc<Catalog>, String>>,
    cap: u64,
    stop: CancellationToken,
}

impl Sessions {
    pub fn new(runtime: Handle, cap: u64) -> Self {
        Self {
            pending: Default::default(),
            runtime,
            cap,
            catalog: OnceLock::new(),
            stop: CancellationToken::new(),
        }
    }

    // Wait for device mode and catalog handoff. Shell-only installations
    // should never start catalog maintenance or load agent history.
    fn catalog(&self) -> Result<Arc<Catalog>, String> {
        self.catalog
            .get_or_init(|| {
                let catalog = Arc::new(Catalog::open()?);
                let manager = Arc::new(AcpManager::new(Some(catalog.clone())));
                catalog.set_acp_manager(manager.clone());
                manager.ensure_reaper_started();
                let stop = self.stop.clone();
                let c = catalog.clone();
                tokio::spawn(async move { c.maintain(&stop).await });
                Ok(catalog)
            })
            .clone()
    }

    pub async fn shutdown(&self) {
        self.stop.cancel();
        if let Some(Ok(c)) = self.catalog.get() {
            c.acp_manager().unwrap().shutdown_all().await;
        }
    }
}

impl SessionService for Sessions {
    fn active_count(&self) -> usize {
        let mut active = self.pending.lock().unwrap().clone();
        if let Some(Ok(c)) = self.catalog.get() {
            active.extend(c.acp_manager().unwrap().live_session_ids());
        }
        active.len()
    }

    fn idle(&self) -> bool {
        self.catalog.get().and_then(|result| result.as_ref().ok())
            .is_none_or(|catalog| !catalog.acp_manager().unwrap().has_pending_work())
            && self.active_count() == 0
    }

    fn prepare_upgrade(&self) -> bool {
        self.pending.lock().unwrap().is_empty()
            && self.catalog.get().and_then(|result| result.as_ref().ok())
                .is_none_or(|catalog| catalog.acp_manager().unwrap().prepare_holder_upgrade())
    }

    fn owns(&self, sid: &str) -> bool {
        self.pending.lock().unwrap().contains(sid)
            || self
                .catalog
                .get()
                .and_then(|c| c.as_ref().ok())
                .is_some_and(|c| c.acp_manager().unwrap().has_session(sid))
    }

    fn connect(
        self: Arc<Self>,
        reply: Box<dyn Fn(HolderMessage) -> bool + Send + Sync>,
    ) -> Box<dyn SessionPeer> {
        let (tx, mut rx) = mpsc::channel::<TerminalMessage>(256);
        let stop = self.stop.child_token();
        let closed = stop.clone();
        self.runtime.spawn(async move {
            loop {
                let event = tokio::select! {
                    _ = closed.cancelled() => break,
                    event = rx.recv() => event,
                };
                let Some(event) = event else { break };
                let Ok(data) = serde_json::to_string(&event) else {
                    break;
                };
                // IPC delivery can wait for a slow socket. Let other Agent
                // tasks make progress while the writer drains.
                if !tokio::task::block_in_place(|| {
                    reply(HolderMessage {
                        msg_type: "session_event".into(),
                        data,
                        ..Default::default()
                    })
                }) {
                    break;
                }
            }
        });
        Box::new(Peer {
            sessions: self.clone(),
            tx,
            stop,
            control: None,
            slots: CatalogSlotLimiter::new(),
            version: None,
        })
    }
}

struct Peer {
    sessions: Arc<Sessions>,
    tx: mpsc::Sender<TerminalMessage>,
    stop: CancellationToken,
    control: Option<tokio::task::JoinHandle<()>>,
    slots: CatalogSlotLimiter,
    version: Option<String>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn catalog_reply(
    c: &Catalog,
    tx: &mpsc::Sender<TerminalMessage>,
    sid: String,
    req_id: String,
    data: &str,
    version: &str,
) {
    let data = match c.request(data).await {
        Ok(page) => {
            let mut payload = serde_json::json!(page);
            if !version.is_empty() {
                payload["client_version"] = version.into();
            }
            payload.to_string()
        }
        Err(error) => {
            tracing::warn!(%error,"session catalog request failed");
            r#"{"error":"session_catalog_unavailable"}"#.into()
        }
    };
    let _ = tx
        .send(TerminalMessage {
            msg_type: "list_sessions_reply".into(),
            session_id: sid,
            req_id,
            data,
            ..Default::default()
        })
        .await;
}

impl SessionPeer for Peer {
    fn dispatch(&mut self, msg: &HolderMessage, ptys: usize, occupied: bool) -> bool {
        if msg.msg_type == "session_attach" {
            self.version = Some(msg.data.clone());
            return true;
        }
        if self.version.is_none()
            || !matches!(
                msg.msg_type.as_str(),
                "session_catalog"
                    | "acp_create"
                    | "acp_resubscribe"
                    | "input"
                    | "kill"
                    | "snapshot"
                    | "resize"
                    | "set_name"
            )
        {
            return false;
        }
        let runtime = self.sessions.runtime.clone();
        let _entered = runtime.enter();
        let sid = msg.session_id.clone();
        let tx = self.tx.clone();
        let catalog = match self.sessions.catalog() {
            Ok(c) => c,
            Err(data) => {
                let _ = tx.try_send(TerminalMessage {
                    msg_type: "error".into(),
                    session_id: sid,
                    data,
                    ..Default::default()
                });
                return true;
            }
        };
        let manager = catalog.acp_manager().unwrap().clone();
        match msg.msg_type.as_str() {
            "acp_resubscribe" => {
                if let Some(session) = manager.get_session(&sid) {
                    session.subscribe_and_replay(tx, 0);
                }
            }
            "session_catalog" => {
                let version = self.version.clone().unwrap();
                if self.control.is_none() {
                    let version = version.clone();
                    let mut changes = catalog.subscribe();
                    let c = catalog.clone();
                    let target = tx.clone();
                    let control_sid = sid.clone();
                    let stop = self.stop.clone();
                    self.control = Some(tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _=stop.cancelled()=>return,
                                result=changes.recv()=>if matches!(result,Err(tokio::sync::broadcast::error::RecvError::Closed)){return}
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            while changes.try_recv().is_ok() {}
                            catalog_reply(
                                &c,
                                &target,
                                control_sid.clone(),
                                "__push__".into(),
                                "",
                                &version,
                            )
                            .await;
                        }
                    }));
                }
                let req_id = msg.req_id.clone();
                let Ok(permit) = self.slots.try_acquire(&msg.data) else {
                    let _ = tx.try_send(TerminalMessage {
                        msg_type: "list_sessions_reply".into(),
                        session_id: sid,
                        req_id,
                        data: r#"{"error":"busy"}"#.into(),
                        ..Default::default()
                    });
                    return true;
                };
                let data = msg.data.clone();
                manager.spawn_tracked(async move {
                    let _permit = permit;
                    catalog_reply(&catalog, &tx, sid, req_id, &data, &version).await;
                });
            }
            "acp_create" => {
                let cap = self.sessions.cap;
                let attempt = msg.attempt;
                let sessions = self.sessions.clone();
                let full = cap > 0
                    && ptys + sessions.active_count() >= cap as usize
                    && !manager.has_session(&sid);
                if occupied || full || !sessions.pending.lock().unwrap().insert(sid.clone()) {
                    let _ = tx.try_send(TerminalMessage {
                        msg_type: "acp_receipt".into(),
                        session_id: sid,
                        req_id: attempt.to_string(),
                        status: "error".into(),
                        data: if full {
                            "Device session limit reached"
                        } else {
                            "Session ID already in use"
                        }
                        .into(),
                        ..Default::default()
                    });
                    return true;
                }
                let data = msg.data.clone();
                tokio::spawn(async move {
                    let result = async {
                        let req: TerminalMessage =
                            serde_json::from_str(&data).map_err(|e| e.to_string())?;
                        let args = crate::acp::AcpCreateArgs::parse(&req.cmd, &req.args)
                            .ok_or("invalid ACP create parameters")?;
                        let env = serde_json::from_str(&req.env).unwrap_or_default();
                        manager
                            .create_session(
                                sid.clone(),
                                req.name,
                                req.cwd,
                                args,
                                env,
                                Some(tx.clone()),
                                ptys,
                                cap,
                            )
                            .await
                            .map(|(_, spawned)| spawned)
                    }
                    .await;
                    sessions.pending.lock().unwrap().remove(&sid);
                    let _ = tx
                        .send(TerminalMessage {
                            msg_type: "acp_receipt".into(),
                            session_id: sid,
                            req_id: attempt.to_string(),
                            status: match result {
                                Ok(true) => "spawned",
                                Ok(false) => "existing",
                                Err(_) => "error",
                            }
                            .into(),
                            data: result.err().unwrap_or_default(),
                            ..Default::default()
                        })
                        .await;
                });
            }
            _ => {
                if !manager.has_session(&sid) && !manager.try_rehydrate_from_catalog(&sid)
                {
                    return false;
                }
                if manager.is_running(&sid) && matches!(msg.msg_type.as_str(), "snapshot" | "input")
                {
                    let _ = tx.try_send(TerminalMessage {
                        msg_type: "acp_live".into(),
                        session_id: sid.clone(),
                        ..Default::default()
                    });
                }
                match msg.msg_type.as_str() {
                    "input" => {
                        manager.dispatch_input(sid, msg.data.clone(), tx);
                    }
                    "kill" => {
                        manager.clone().spawn_tracked(async move {
                            manager.kill_session(&sid).await;
                        });
                    }
                    "snapshot" => {
                        manager.subscribe_and_replay(&sid, tx, 0);
                    }
                    "set_name" => manager.rename_session(&sid, msg.name.clone()),
                    _ => {}
                }
            }
        }
        true
    }
}

#[tokio::test]
async fn pending_catalog_work_blocks_retirement_without_using_session_quota() {
    let manager = AcpManager::new_deferred(None);
    let (tx, rx) = tokio::sync::oneshot::channel();
    manager.spawn_tracked(async move { let _ = rx.await; });
    assert!(manager.has_pending_work());
    assert!(!manager.prepare_holder_upgrade());
    assert!(manager.live_session_ids().is_empty());
    tx.send(()).unwrap();
    tokio::task::yield_now().await;
    assert!(!manager.has_pending_work());
    assert!(manager.prepare_holder_upgrade());
}
