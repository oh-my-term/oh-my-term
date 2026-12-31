use super::*;

impl SessionState {
    pub(in crate::acp) fn subscribe(
        &mut self,
        session: SessionIdentity<'_>,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
        request: ViewerReplayRequest<'_>,
        available_providers: Vec<crate::llm_proxy::LlmProviderPublicInfo>,
        disk_agent: Option<&crate::acp_registry::AcpAgentDescriptor>,
        start_pump: impl FnOnce(Arc<Mutex<()>>, ViewerReplay, usize) -> SubscriberEntry,
    ) {
        let ViewerReplayRequest {
            after_seq,
            client_history_epoch,
            history_page_size,
            resume_history,
            sync_request_id,
        } = request;
        let mut previous_writer = None;
        let mut previous_history_page_size = 0usize;
        self.subscribers.retain(|existing| {
            if existing.viewer_tx.same_channel(viewer_tx) {
                previous_writer = Some(existing.writer.clone());
                previous_history_page_size = existing.history_page_size;
            } else if !existing.viewer_tx.is_closed() {
                return true;
            }
            existing.abort_handle.abort();
            false
        });
        let effective_history_page_size = if history_page_size > 0 {
            history_page_size
        } else {
            previous_history_page_size
        };
        let paged = effective_history_page_size > 0;
        let writer = previous_writer.unwrap_or_default();

        let latest_seq = self.next_seq.saturating_sub(1);
        let floor = self.history_floor();
        let delta = after_seq > 0
            && after_seq <= latest_seq
            && client_history_epoch == Some(self.history_epoch.as_str())
            && (after_seq == latest_seq || (floor > 0 && floor <= after_seq.saturating_add(1)));
        let mut effective_after_seq = if delta { after_seq } else { 0 };
        let resume_from =
            (paged && resume_history && delta && after_seq < latest_seq).then_some(after_seq);
        let history = if resume_from.is_some() {
            Vec::new()
        } else if paged {
            self.history_window_own(
                effective_after_seq,
                self.next_seq,
                effective_history_page_size,
            )
        } else {
            self.history
                .iter()
                .filter(|(event, _)| event.seq > effective_after_seq)
                .map(|(event, _)| event.clone())
                .collect()
        };
        let first_replayed_seq = resume_from.map_or_else(
            || history.first().map_or(0, |event| event.seq),
            |cursor| cursor + 1,
        );
        if paged
            && effective_after_seq < latest_seq
            && first_replayed_seq != effective_after_seq + 1
        {
            // 首次打开时限制到尾页，快照起点同时标记这段独立的历史。
            effective_after_seq = 0;
        }
        let mut begin = json!({
            "type": "snapshot_begin",
            "after_seq": effective_after_seq,
            "first_seq": first_replayed_seq,
            "latest_seq": latest_seq,
            "history_epoch": self.history_epoch,
            "agent_id": session.agent_id,
            "agent_name": session.agent_name,
            "acp_session_id": self.acp_session_id,
            "previous_conversation": self.previous_conversation,
            "cwd": self.cwd,
            "permission_mode": self.permission_mode.as_str(),
            "yolo": self.permission_mode == AcpPermissionMode::Yolo,
            "provider_id": self.provider_id,
            "available_providers": available_providers,
            "selected_model_id": self.selected_model_id,
            "prompt_capabilities": self.prompt_capabilities,
            "capabilities": self.omtc_capabilities_json(),
            "session_capabilities": self.session_capabilities_json(),
            "active_goal": self.active_goal,
            "state": self.agent_state,
        });
        let legacy_banner = if self.sleeping {
            disk_agent.and_then(|a| {
                a.legacy_adapter_metadata()
                    .map(|(legacy_pkg, recommended_pkg, ver)| {
                        json!({
                            "agent_id": a.id,
                            "legacy_package": legacy_pkg,
                            "recommended_package": recommended_pkg,
                            "agent_version": ver,
                        })
                    })
            })
        } else {
            self.legacy_adapter.clone().map(|mut legacy| {
                if disk_agent.is_some_and(|a| !a.is_legacy_adapter()) {
                    legacy["installed_ready"] = true.into();
                }
                legacy
            })
        };
        begin["legacy_adapter"] = legacy_banner.unwrap_or(Value::Null);
        if !self.claude_tasks.is_empty() {
            begin["background_tasks"] = json!(self.claude_tasks);
        }
        if paged {
            begin["history_paged"] = true.into();
            begin["history_floor"] = floor.into();
            if let Some(restored) = &self.restored_history {
                begin["restored_history"] = json!(restored);
            }
        }
        if let Some(request_id) = sync_request_id {
            begin["sync_request_id"] = request_id.into();
        }
        let mut replay = vec![AcpWireEvent::snapshot(begin)];
        // Current metadata is needed even when a delta contains no new history.
        let bounded =
            |event| AcpWireEvent::snapshot(enforce_wire_event_budget(event, MAX_WIRE_EVENT_BYTES));
        if let Some(ready) = &self.ready_event
            && (floor != 1 || first_replayed_seq > 1 || effective_after_seq > 0)
        {
            replay.push(bounded(ready.clone()));
        }
        if let Some(mode_id) = &self.latest_mode {
            replay.push(bounded(
                json!({ "type": "mode_update", "mode_id": truncate_str(mode_id, 256) }),
            ));
        }
        if let Some(opts) = &self.latest_config_options {
            replay.push(bounded(
                json!({ "type": "config_update", "config_options": opts }),
            ));
        }
        if let Some(models) = &self.latest_models {
            replay.push(bounded(
                json!({ "type": "models_update", "models": models }),
            ));
        }
        if let Some(usage) = &self.latest_usage {
            replay.push(bounded(usage.clone()));
        }
        if let Some(quota) = &self.latest_subscription_quota {
            replay.push(bounded(quota.clone()));
        }
        if let Some(commands) = &self.latest_commands {
            replay.push(bounded(
                json!({ "type": "available_commands", "commands": commands }),
            ));
        }
        if let Some(plan) = &self.latest_plan {
            replay.push(bounded(plan.clone()));
        }
        if matches!(self.agent_state.as_str(), "starting" | "resuming")
            && let Some(step) = &self.latest_startup_step
        {
            replay.push(AcpWireEvent::snapshot(step.clone()));
        }
        let mut replayed_perm_ids = HashSet::new();
        for ev in history {
            if ev.event.get("type").and_then(Value::as_str) == Some("permission_request")
                && let Some(rid) = ev.event.get("request_id").and_then(Value::as_str)
            {
                replayed_perm_ids.insert(rid.to_owned());
            }
            replay.push(ev);
        }
        let mut settle = Vec::new();
        for (rid, pending) in &self.pending_permissions {
            if !replayed_perm_ids.contains(rid.as_str()) {
                settle.push(bounded(pending.event.clone()));
            }
        }
        // Historical queue_update events must not overwrite the current queue.
        settle.push(AcpWireEvent::snapshot(self.queue_update()));
        settle.push(AcpWireEvent::snapshot(json!({
            "type": "keep_alive_update",
            "keep_alive": self.keep_alive,
        })));
        settle.push(AcpWireEvent::snapshot(json!({
            "type": "auto_retry_update",
            "auto_retry_limit": self.auto_retry_limit,
            "pending": self.auto_retry_pending,
            "status": self.auto_retry_status,
        })));
        settle.push(AcpWireEvent::snapshot(json!({
            "type": "edit_capability_update",
            "can_edit_last_message": self.can_edit_last_message(),
            "edit_mode": self.edit_last_message_mode(),
        })));
        let mut end = json!({
            "type": "snapshot_end",
            "latest_seq": latest_seq,
            "history_epoch": self.history_epoch,
            "state": self.agent_state,
            "running": self.running,
            "exit_code": self.exit_code,
            "pending_permission_ids": self.pending_permissions.keys().collect::<Vec<_>>(),
        });
        if let Some(request_id) = sync_request_id {
            end["sync_request_id"] = request_id.into();
        }
        let end = AcpWireEvent::snapshot(end);

        let snapshot = ViewerReplay {
            replay,
            settle,
            end,
            latest_seq,
            resume: resume_from.map(|cursor| (self.history_epoch.clone(), cursor)),
        };
        self.subscribers
            .push(start_pump(writer, snapshot, effective_history_page_size));
    }

    pub(in crate::acp) fn replay_page(
        &self,
        epoch: &str,
        subscriber_resync: &Arc<std::sync::atomic::AtomicBool>,
        cursor: u64,
        latest_seq: u64,
        history_page_size: usize,
    ) -> Option<Vec<Arc<AcpWireEvent>>> {
        if self.deleted
            || self.history_epoch != epoch
            || !self
                .subscribers
                .iter()
                .any(|sub| Arc::ptr_eq(&sub.resync_needed, subscriber_resync))
        {
            return None;
        }
        Some(self.history_after(cursor, latest_seq, history_page_size))
    }

    pub(in crate::acp) fn subscribed_history_channel(
        &self,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
    ) -> Option<mpsc::Sender<Arc<Vec<u8>>>> {
        self.subscribers
            .iter()
            .find(|sub| sub.viewer_tx.same_channel(viewer_tx))
            .and_then(|sub| sub.history_tx.clone())
    }

    pub(in crate::acp) fn history_reply(
        &self,
        request_id: String,
        history_epoch: String,
        read: HistoryRead,
    ) -> Option<(Value, Vec<Arc<AcpWireEvent>>)> {
        let mut reply = json!({"request_id": request_id, "history_epoch": history_epoch});
        let mut events = Vec::new();
        if self.deleted {
            return None;
        }
        let current = history_epoch == self.history_epoch;
        if !current {
            reply["error"] = "history_epoch_mismatch".into();
        }
        match read {
            HistoryRead::Page { before_seq, limit } => {
                reply["type"] = "history_page".into();
                reply["before_seq"] = before_seq.into();
                reply["history_floor"] = self.history_floor().into();
                if current {
                    if before_seq == 0 || before_seq > self.next_seq || limit == 0 {
                        reply["error"] = "invalid_cursor".into();
                    } else {
                        events = self.history_window(0, before_seq, limit);
                    }
                }
            }
            HistoryRead::Detail { mut seqs } => {
                reply["type"] = "history_detail".into();
                if current && (seqs.is_empty() || seqs.len() > MAX_HISTORY_DETAILS) {
                    reply["error"] = "invalid_cursor".into();
                } else if current {
                    seqs.sort_unstable();
                    seqs.dedup();
                    let mut total = 0;
                    for seq in seqs {
                        let item = self
                            .history
                            .binary_search_by_key(&seq, |(e, _)| e.seq)
                            .ok()
                            .map(|index| self.history[index].clone())
                            .or_else(|| {
                                self.history_archive
                                    .as_ref()
                                    .and_then(|archive| archive.read_event(seq))
                            })
                            .or_else(|| self.read_fork_ancestor_event(seq));
                        let Some((event, bytes)) = item.filter(|(e, _)| e.has_detail() || e.event["detail_expired"] == true) else {
                            continue;
                        };
                        if !events.is_empty() && total + bytes > MAX_HISTORY_PAGE_BYTES {
                            break;
                        }
                        events.push(event);
                        total += bytes;
                    }
                    if events.is_empty() {
                        reply["error"] = "history_unavailable".into();
                    }
                }
            }
        }
        Some((reply, events))
    }

    pub(in crate::acp) fn record_startup_error(&mut self, event: Value) -> bool {
        self.emit_event(event);
        if !self.exit_emitted && self.agent_state != "error" {
            self.agent_state = "error".into();
            self.emit_event(json!({"type":"agent_status", "state":"error"}));
        }
        self.exit_emitted
    }

    // Assign a sequence only when publishing. A subscriber can never have
    // observed a partial version of a numbered event.
    pub(in crate::acp) fn queue_text(&mut self, kind: &'static str, turn_id: String, text: String) {
        if text.is_empty() {
            return;
        }
        let now = tokio::time::Instant::now();
        if let Some(batch) = &mut self.pending_text
            && batch.kind == kind && batch.turn_id == turn_id
            && batch.deadline > now && batch.text.len() + text.len() <= 8192
        {
            batch.text.push_str(&text);
            return;
        }
        self.flush_text();
        let delay = if kind == "agent_thought_chunk" { 100 } else { 40 };
        self.pending_text = Some(PendingText {
            kind,
            turn_id,
            text: if text.len() > MAX_TEXT_FIELD_BYTES { truncate_str(&text, MAX_TEXT_FIELD_BYTES) } else { text },
            deadline: now + Duration::from_millis(delay),
        });
    }

    pub(in crate::acp) fn flush_text(&mut self) {
        if let Some(batch) = self.pending_text.take() {
            self.publish_event(json!({
                "type": batch.kind, "turn_id": batch.turn_id, "text": batch.text,
            }), now_ms());
        }
    }

    pub(in crate::acp) fn emit_event(&mut self, event: Value) -> u64 {
        self.flush_text();
        self.publish_event(event, now_ms())
    }

    pub(in crate::acp) fn emit_event_with_ts(&mut self, event: Value, ts: u64) -> u64 {
        self.flush_text();
        self.publish_event(event, ts)
    }

    fn publish_event(&mut self, event: Value, ts: u64) -> u64 {
        let prev_floor = self.history_floor();
        let bounded_event = enforce_wire_event_budget(event, MAX_WIRE_EVENT_BYTES);
        let seq = self.next_seq;
        self.next_seq += 1;
        let wire = AcpWireEvent {
            v: 1,
            seq,
            ts,
            event: bounded_event,
        };
        let mut bytes = wire.encode();
        let encoded_len = bytes.len();
        if let Some(archive) = self.history_archive.as_mut() {
            archive.append_encoded(seq, &bytes);
        }
        self.history.push_back((Arc::new(wire), encoded_len));
        self.history_bytes += encoded_len;
        while self.history.len() > MAX_HISTORY_EVENTS || self.history_bytes > MAX_HISTORY_BYTES {
            if let Some((_, bytes)) = self.history.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }
        let new_floor = self.history_floor();
        let evicted = prev_floor > 0 && new_floor > prev_floor;
        if self.subscribers.is_empty() {
            return seq;
        }
        if evicted && bytes.last() == Some(&b'}') {
            // 正文已编码，通知订阅者下界时只追加顶层元数据。
            bytes.pop();
            bytes.extend_from_slice(b",\"history_floor\":");
            let _ = serde_json::to_writer(&mut bytes, &new_floor);
            bytes.extend_from_slice(b",\"history_epoch\":");
            let _ = serde_json::to_writer(&mut bytes, &self.history_epoch);
            bytes.push(b'}');
        }
        self.broadcast_event(bytes);
        seq
    }

    pub(in crate::acp) fn broadcast_event(&mut self, bytes: Vec<u8>) {
        let bytes = Arc::new(bytes);
        self.subscribers.retain(|entry| {
            if !entry.viewer_tx.is_closed() {
                match entry.sub_tx.try_send(bytes.clone()) {
                    Ok(()) => return true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        // The pump sends resync_required once the viewer can accept it.
                        entry.resync_needed.store(true, Ordering::Release);
                        return true;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {}
                }
            }
            entry.abort_handle.abort();
            false
        });
    }

    pub(in crate::acp) fn queue_update(&self) -> Value {
        let items: Vec<_> = self
            .queued_prompts
            .iter()
            .map(|q| {
                let attachments: Vec<_> = q
                    .attachments
                    .iter()
                    .map(|att| {
                        json!({
                            "kind": att.kind,
                            "name": att.name,
                            "path": att.path,
                            "mime_type": att.mime_type,
                        })
                    })
                    .collect();
                json!({
                    "queue_id": q.queue_id,
                    "inserting": self.prompt_dispatch.as_ref().is_some_and(|d| d.steering && d.queue_id == q.queue_id),
                    "prioritized": self.prioritized.as_ref() == Some(&q.queue_id),
                    "client_req_id": q.client_req_id,
                    "text": truncate_str(&q.text, 512),
                    "full_text": truncate_str(&q.text, MAX_TEXT_FIELD_BYTES),
                    "attachments_count": q.attachments.len(),
                    "attachments": attachments,
                    "delivery_unknown": q.delivery_unknown,
                    "created_at_ms": q.created_at_ms,
                })
            })
            .collect();
        let mut update = json!({ "type": "queue_update", "items": items });
        if let Some(head) = self.next_waiting_prompt()
            && self.can_interrupt_for(&head.queue_id)
        {
            update["interrupt"] = json!({
                "queue_id": head.queue_id,
                "turn_id": self.active_turn_id,
                "child_gen": self.child_gen,
            });
        }
        update
    }

    fn own_history_floor(&self) -> u64 {
        let ram = self
            .history
            .front()
            .map(|(event, _)| event.seq)
            .filter(|&seq| seq > 0);
        let archive = self
            .history_archive
            .as_ref()
            .and_then(|archive| archive.floor())
            .filter(|&seq| seq > 0);
        match (ram, archive) {
            (Some(r), Some(a)) => r.min(a),
            (Some(r), None) => r,
            (None, Some(a)) => a,
            (None, None) => 0,
        }
    }

    pub(in crate::acp) fn history_floor(&self) -> u64 {
        fork_ancestors_floor(self.own_history_floor(), &self.fork_ancestors)
    }

    fn read_fork_ancestor_event(&self, seq: u64) -> Option<(Arc<AcpWireEvent>, usize)> {
        if seq == 0 || self.fork_ancestors.is_empty() {
            return None;
        }
        let own_floor = self.own_history_floor();
        if own_floor <= 1 || seq >= own_floor {
            return None;
        }
        let mut expected_tip = own_floor.saturating_sub(1);
        for seg in &self.fork_ancestors {
            if expected_tip != seg.cutoff_seq {
                break;
            }
            let seg_floor = seg.floor()?;
            if seq >= seg_floor && seq <= seg.cutoff_seq {
                return seg.archive.read_event(seq);
            }
            expected_tip = seg_floor.saturating_sub(1);
            if expected_tip == 0 {
                break;
            }
        }
        None
    }

    fn history_window_own(&self, after: u64, before: u64, limit: usize) -> Vec<Arc<AcpWireEvent>> {
        let max_count = limit.min(MAX_HISTORY_PAGE_EVENTS);
        let end = self
            .history
            .partition_point(|(event, _)| event.seq < before);
        let ram_events = self
            .history
            .range(..end)
            .rev()
            .take_while(|(event, _)| event.seq > after);
        let mut page = Vec::new();
        let mut total = 0usize;
        let budget_exhausted =
            Self::extend_history_page(&mut page, &mut total, ram_events, max_count);
        let ram_first = self.history.front().map_or(u64::MAX, |(event, _)| event.seq);
        let next_before = page.last().map_or(before, |event| event.seq);
        if !budget_exhausted
            && page.len() < max_count
            && next_before > after.saturating_add(1)
            && next_before <= ram_first
            && let Some(archive) = self.history_archive.as_ref()
        {
            archive.extend_window_descending(
                after,
                next_before,
                max_count,
                MAX_HISTORY_PAGE_BYTES,
                &mut page,
                &mut total,
            );
        }
        page.reverse();
        page
    }

    pub(in crate::acp) fn history_window(&self, after: u64, before: u64, limit: usize) -> Vec<Arc<AcpWireEvent>> {
        let max_count = limit.min(MAX_HISTORY_PAGE_EVENTS);
        let end = self
            .history
            .partition_point(|(event, _)| event.seq < before);
        let ram_events = self
            .history
            .range(..end)
            .rev()
            .take_while(|(event, _)| event.seq > after);
        let mut page = Vec::new();
        let mut total = 0usize;
        let mut budget_exhausted =
            Self::extend_history_page(&mut page, &mut total, ram_events, max_count);
        let ram_first = self.history.front().map_or(u64::MAX, |(event, _)| event.seq);
        let mut next_before = page.last().map_or(before, |event| event.seq);
        if !budget_exhausted
            && page.len() < max_count
            && next_before > after.saturating_add(1)
            && next_before <= ram_first
            && let Some(archive) = self.history_archive.as_ref()
        {
            budget_exhausted = archive.extend_window_descending(
                after,
                next_before,
                max_count,
                MAX_HISTORY_PAGE_BYTES,
                &mut page,
                &mut total,
            );
            next_before = page.last().map_or(next_before, |event| event.seq);
        }
        let own_floor = self.own_history_floor();
        if !budget_exhausted
            && page.len() < max_count
            && next_before > after.saturating_add(1)
            && own_floor > 1
            && next_before <= own_floor
            && !self.fork_ancestors.is_empty()
        {
            let mut expected_tip = own_floor.saturating_sub(1);
            for seg in &self.fork_ancestors {
                if expected_tip != seg.cutoff_seq {
                    break;
                }
                let Some(seg_floor) = seg.floor() else {
                    break;
                };
                if next_before > seg_floor {
                    let seg_before = next_before.min(seg.cutoff_seq.saturating_add(1));
                    let before_len = page.len();
                    budget_exhausted = seg.archive.extend_window_descending(
                        after,
                        seg_before,
                        max_count,
                        MAX_HISTORY_PAGE_BYTES,
                        &mut page,
                        &mut total,
                    );
                    next_before = page.last().map_or(next_before, |event| event.seq);
                    if budget_exhausted || page.len() >= max_count || next_before <= after.saturating_add(1) {
                        break;
                    }
                    // If this segment failed to reach its floor (e.g. truncated/corrupted mid-read),
                    // stop here so we never jump across a sequence gap into an older ancestor.
                    if page.len() == before_len || next_before > seg_floor {
                        break;
                    }
                }
                expected_tip = seg_floor.saturating_sub(1);
                if expected_tip == 0 {
                    break;
                }
            }
        }
        page.reverse();
        page
    }

    pub(in crate::acp) fn history_after(&self, cursor: u64, through: u64, limit: usize) -> Vec<Arc<AcpWireEvent>> {
        let max_count = limit.min(MAX_HISTORY_PAGE_EVENTS);
        let mut page: Vec<Arc<AcpWireEvent>> = Vec::new();
        let mut total = 0usize;
        let mut budget_exhausted = false;
        let own_floor = self.own_history_floor();
        if own_floor > 1 && cursor.saturating_add(1) < own_floor && !self.fork_ancestors.is_empty() {
            let mut valid_chain = Vec::new();
            let mut expected_tip = own_floor.saturating_sub(1);
            for seg in &self.fork_ancestors {
                if expected_tip != seg.cutoff_seq {
                    break;
                }
                let Some(seg_floor) = seg.floor() else {
                    break;
                };
                valid_chain.push((seg, seg_floor));
                expected_tip = seg_floor.saturating_sub(1);
                if expected_tip == 0 {
                    break;
                }
            }
            for (seg, seg_floor) in valid_chain.into_iter().rev() {
                if budget_exhausted || page.len() >= max_count {
                    break;
                }
                let next_cursor = page.last().map_or(cursor, |event| event.seq);
                let seg_through = through.min(seg.cutoff_seq);
                if seg_through > next_cursor && seg_through >= seg_floor {
                    budget_exhausted = seg.archive.extend_after_ascending(
                        next_cursor,
                        seg_through,
                        max_count,
                        MAX_HISTORY_PAGE_BYTES,
                        &mut page,
                        &mut total,
                    );
                }
            }
        }
        let ram_first = self.history.front().map_or(u64::MAX, |(event, _)| event.seq);
        let after_ancestors_cursor = page.last().map_or(cursor, |event| event.seq);
        if !budget_exhausted
            && page.len() < max_count
            && after_ancestors_cursor.saturating_add(1) < ram_first
            && let Some(archive) = self.history_archive.as_ref()
        {
            let archive_through = through.min(ram_first.saturating_sub(1));
            if archive_through > after_ancestors_cursor {
                budget_exhausted = archive.extend_after_ascending(
                    after_ancestors_cursor,
                    archive_through,
                    max_count,
                    MAX_HISTORY_PAGE_BYTES,
                    &mut page,
                    &mut total,
                );
            }
        }
        if !budget_exhausted && page.len() < max_count {
            let next_cursor = page.last().map_or(cursor, |event| event.seq);
            if next_cursor < through {
                let start = self
                    .history
                    .partition_point(|(event, _)| event.seq <= next_cursor);
                let ram_events = self
                    .history
                    .range(start..)
                    .take_while(|(event, _)| event.seq <= through);
                Self::extend_history_page(&mut page, &mut total, ram_events, max_count);
            }
        }
        page
    }

    fn extend_history_page<'a>(
        events: &mut Vec<Arc<AcpWireEvent>>,
        total: &mut usize,
        entries: impl Iterator<Item = &'a (Arc<AcpWireEvent>, usize)>,
        max_count: usize,
    ) -> bool {
        for (event, bytes) in entries {
            if events.len() >= max_count {
                return false;
            }
            let (summary, len) = event.history_summary(*bytes);
            // 单个事件已受单帧上限约束。跨过分页预算时仍需能取回这一条。
            if !events.is_empty() && *total + len > MAX_HISTORY_PAGE_BYTES {
                return true;
            }
            events.push(summary);
            *total += len;
        }
        false
    }

    pub(in crate::acp) fn can_fork_edit_last_message(&self) -> bool {
        if self.has_active_background_tasks() {
            return false;
        }
        match &self.fork_edit_prev_point {
            Some(ForkEditPoint::FreshSession) => true,
            Some(ForkEditPoint::AtMessage(_)) => self.supports_fork_session,
            None => false,
        }
    }

    pub(in crate::acp) fn edit_last_message_mode(&self) -> Option<&'static str> {
        if self.last_rewind_cursor_id.is_some() {
            Some("rewind")
        } else if self.has_command("undo") || self.has_command("rewind") {
            Some("slash_undo")
        } else if self.can_fork_edit_last_message() {
            Some("fork")
        } else {
            None
        }
    }

    pub(in crate::acp) fn can_edit_last_message(&self) -> bool {
        self.edit_last_message_mode().is_some()
    }

    pub(in crate::acp) fn edit_capability_event(&self) -> Value {
        let mode = self.edit_last_message_mode();
        json!({
            "type": "edit_capability_update",
            "can_edit_last_message": mode.is_some(),
            "edit_mode": mode,
        })
    }

    pub(in crate::acp) fn session_capabilities_json(&self) -> Value {
        json!({
            "load": self.supports_load_session,
            "list": self.supports_list_sessions,
            "fork": self.supports_fork_session,
        })
    }

    pub(in crate::acp) fn omtc_capabilities_json(&self) -> Value {
        json!({
            "attachments": true,
            "queue": true,
            "subagents": true,
            "sub_term": true,
            "login_resume": true,
            "new_session": true,
            "load_session": self.supports_load_session,
            "list_sessions": self.supports_list_sessions,
            "fork_session": self.supports_fork_session,
        })
    }

    pub(in crate::acp) fn has_command(&self, name: &str) -> bool {
        self.latest_commands
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|cmd| {
                    cmd.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                })
            })
    }
}
