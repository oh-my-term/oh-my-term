use super::*;

impl AcpSession {
    pub(in crate::acp) fn emit_event(&self, event: Value) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.emit_event(event)
    }

    pub(crate) fn subscribe_and_replay(
        self: &Arc<Self>,
        viewer_tx: mpsc::Sender<TerminalMessage>,
        history_page_size: usize,
    ) {
        self.subscribe_and_replay_with_epoch(viewer_tx, 0, None, history_page_size, false, None);
    }

    pub(crate) fn subscribe_and_replay_with_epoch(
        self: &Arc<Self>,
        viewer_tx: mpsc::Sender<TerminalMessage>,
        after_seq: u64,
        client_history_epoch: Option<&str>,
        history_page_size: usize,
        resume_history: bool,
        sync_request_id: Option<&str>,
    ) {
        // Discover available providers and on-disk adapter status outside the session
        // state lock to avoid blocking state transitions on filesystem reads.
        let available_providers =
            crate::llm_proxy::discover_public_providers_for_agent(&self.agent_id);
        let disk_agent = crate::acp_registry::discover_agents_cached()
            .into_iter()
            .find(|a| a.id == self.agent_id && a.available);
        let (sub_tx, mut sub_rx) = mpsc::channel::<Arc<Vec<u8>>>(SUBSCRIBER_QUEUE_CAP);
        let (history_tx, mut history_rx) = mpsc::channel::<Arc<Vec<u8>>>(2);
        let resync_needed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.subscribe(
            self.identity(),
            &viewer_tx,
            ViewerReplayRequest {
                after_seq,
                client_history_epoch,
                history_page_size,
                resume_history,
                sync_request_id,
            },
            available_providers,
            disk_agent.as_ref(),
            |writer, snapshot, effective_history_page_size| {
                let ViewerReplay {
                    replay,
                    settle,
                    end,
                    latest_seq,
                    resume,
                } = snapshot;
                let pump_viewer = viewer_tx.clone();
                let pump_resync = resync_needed.clone();
                let pump_sid = self.id.clone();
                let pump_writer = writer.clone();
                let paged = effective_history_page_size > 0;
                let resume = resume.map(|(epoch, cursor)| (Arc::downgrade(self), epoch, cursor));
                let handle = tokio::spawn(async move {
                    // abort() returns before an in-flight send finishes. Serialize replacements.
                    let _writer = pump_writer.lock().await;
                    let output = |bytes: &[u8]| TerminalMessage {
                        msg_type: "output".into(),
                        session_id: pump_sid.clone(),
                        data: BASE64.encode(bytes),
                        ..Default::default()
                    };
                    for event in replay {
                        if pump_viewer.send(output(&event.encode())).await.is_err() {
                            return;
                        }
                    }
                    if let Some((session, epoch, mut cursor)) = resume {
                        // 从浏览中的游标向后补齐。每次只借用一页，发送时不持有状态锁。
                        while cursor < latest_seq {
                            let page = {
                                let Some(session) = session.upgrade() else {
                                    return;
                                };
                                let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                                let Some(page) = st.replay_page(
                                    &epoch,
                                    &pump_resync,
                                    cursor,
                                    latest_seq,
                                    effective_history_page_size,
                                ) else {
                                    return;
                                };
                                page
                            };
                            if !page
                                .iter()
                                .enumerate()
                                .all(|(i, event)| event.seq == cursor + i as u64 + 1)
                                || page.is_empty()
                            {
                                // 实时写入可能已淘汰待补的序号。客户端保留已收到的前缀并重新同步。
                                let _ = pump_viewer.send(output(&end.encode())).await;
                                return;
                            }
                            for event in page {
                                cursor = event.seq;
                                if pump_viewer.send(output(&event.encode())).await.is_err() {
                                    return;
                                }
                            }
                            tokio::task::yield_now().await;
                        }
                    }
                    for event in settle.into_iter().chain(std::iter::once(end)) {
                        if pump_viewer.send(output(&event.encode())).await.is_err() {
                            return;
                        }
                    }
                    // 分页有独立的小队列，慢速历史读取不能挤掉实时消息或审批。
                    while let Some(bytes) = tokio::select! {
                        biased;
                        live = sub_rx.recv() => live,
                        Some(reply) = history_rx.recv(), if paged => Some(reply),
                    } {
                        if pump_resync.load(Ordering::Acquire) {
                            let resync = AcpWireEvent::new(0, json!({ "type": "resync_required" }));
                            let _ = pump_viewer.send(output(&resync.encode())).await;
                            return;
                        }
                        if pump_viewer.send(output(&bytes)).await.is_err() {
                            return;
                        }
                    }
                });
                SubscriberEntry {
                    writer,
                    viewer_tx: viewer_tx.clone(),
                    sub_tx,
                    history_tx: paged.then_some(history_tx),
                    history_page_size: effective_history_page_size,
                    resync_needed,
                    abort_handle: handle.abort_handle(),
                }
            },
        );
    }

    pub(in crate::acp) async fn read_history(
        &self,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
        request_id: String,
        history_epoch: String,
        read: HistoryRead,
    ) {
        if request_id.is_empty() || request_id.len() > 128 || history_epoch.len() > 128 {
            return;
        }
        let tx = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.subscribed_history_channel(viewer_tx)
        };
        let Some(tx) = tx else { return };
        // 先预留回复位置。重连后旧订阅的通道会关闭，排队的请求不能转交给新订阅。
        let Ok(permit) = tx.reserve().await else {
            return;
        };
        let Some((mut reply, events)) = ({
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.history_reply(request_id, history_epoch, read)
        }) else {
            return;
        };
        reply["events"] = json!(events.iter().map(Arc::as_ref).collect::<Vec<_>>());
        permit.send(Arc::new(AcpWireEvent::new(0, reply).encode()));
    }
}
