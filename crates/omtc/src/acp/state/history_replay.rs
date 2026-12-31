use super::*;

impl SessionState {
    pub(in crate::acp) fn set_suppress_replay_updates(&mut self, suppress: bool) {
        self.suppress_replay_updates = suppress;
    }

    pub(in crate::acp) fn begin_history_replay(&mut self, buffered: bool) {
        self.suppress_replay_updates = false;
        self.replaying_history = true;
        self.replay_buffer = buffered.then(VecDeque::new);
        self.replay_buffer_bytes = 0;
        self.replay_user_buf.clear();
        self.replay_user_ts_ms = None;
        self.replay_turn_seq = 0;
        self.replay_active_turn_id.clear();
        self.replay_fork_user_turns = 0;
        self.replay_fork_prev_point = None;
        self.replay_fork_last_msg_id = None;
    }

    fn push_replay_event(&mut self, ev: Value) {
        if let Some(ref mut buf) = self.replay_buffer {
            let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
            if matches!(ev_type, "agent_message_chunk" | "agent_thought_chunk")
                && let Some((last, last_bytes)) = buf.back_mut()
                && last.get("type").and_then(Value::as_str) == Some(ev_type)
                && last.get("turn_id") == ev.get("turn_id")
                && let (Some(prev), Some(next)) = (
                    last.get("text").and_then(Value::as_str),
                    ev.get("text").and_then(Value::as_str),
                )
                && prev.len() + next.len() <= MAX_TEXT_FIELD_BYTES
            {
                let mut merged = prev.to_string();
                merged.push_str(next);
                last["text"] = Value::String(merged);
                if let Some(next_ts) = crate::acp_history_replay::event_replay_ts_ms(&ev) {
                    crate::acp_history_replay::stamp_replay_event_ts(last, next_ts);
                }
                self.replay_buffer_bytes = self.replay_buffer_bytes.saturating_sub(*last_bytes);
                let new_bytes = serde_json::to_string(last).map(|s| s.len()).unwrap_or(*last_bytes);
                *last_bytes = new_bytes;
                self.replay_buffer_bytes += new_bytes;
                while buf.len() > MAX_HISTORY_EVENTS || self.replay_buffer_bytes > MAX_HISTORY_BYTES {
                    if let Some((_, b)) = buf.pop_front() {
                        self.replay_buffer_bytes = self.replay_buffer_bytes.saturating_sub(b);
                    } else {
                        break;
                    }
                }
                return;
            }
            let bounded = enforce_wire_event_budget(ev, MAX_WIRE_EVENT_BYTES);
            let bytes = serde_json::to_string(&bounded).map(|s| s.len()).unwrap_or(0);
            self.replay_buffer_bytes += bytes;
            buf.push_back((bounded, bytes));
            while buf.len() > MAX_HISTORY_EVENTS || self.replay_buffer_bytes > MAX_HISTORY_BYTES {
                if let Some((_, b)) = buf.pop_front() {
                    self.replay_buffer_bytes = self.replay_buffer_bytes.saturating_sub(b);
                } else {
                    break;
                }
            }
        } else {
            self.emit_event(ev);
        }
    }

    fn flush_replay_user_buf(&mut self) {
        if self.replay_user_buf.is_empty() {
            self.replay_user_ts_ms = None;
            return;
        }
        let text = std::mem::take(&mut self.replay_user_buf);
        let user_ts = self.replay_user_ts_ms.take();
        self.replay_turn_seq += 1;
        let turn_id = format!("replay-{}", self.replay_turn_seq);
        self.replay_active_turn_id = turn_id.clone();
        if self.replay_fork_user_turns == 0 {
            self.replay_fork_prev_point = Some(ForkEditPoint::FreshSession);
        } else {
            self.replay_fork_prev_point = self
                .replay_fork_last_msg_id
                .clone()
                .map(ForkEditPoint::AtMessage);
        }
        self.replay_fork_last_msg_id = None;
        self.replay_fork_user_turns = self.replay_fork_user_turns.saturating_add(1);
        let mut ev = json!({
            "type": "user_message",
            "turn_id": turn_id,
            "text": truncate_str(&text, MAX_TEXT_FIELD_BYTES),
            "replayed": true,
        });
        if let Some(ts) = user_ts {
            crate::acp_history_replay::stamp_replay_event_ts(&mut ev, ts);
        }
        self.push_replay_event(ev);
    }

    pub(in crate::acp) fn finish_history_replay(&mut self) -> Vec<Value> {
        self.flush_replay_user_buf();
        self.replaying_history = false;
        self.replay_buffer_bytes = 0;
        self.replay_buffer
            .take()
            .map(|buf| buf.into_iter().map(|(ev, _)| ev).collect())
            .unwrap_or_default()
    }

    pub(in crate::acp) fn clear_replay_on_abort(&mut self) {
        self.provider_switching = false;
        self.replaying_history = false;
        self.replay_buffer = None;
        self.replay_buffer_bytes = 0;
        self.replay_user_buf.clear();
        self.replay_user_ts_ms = None;
        self.replay_fork_user_turns = 0;
        self.replay_fork_prev_point = None;
        self.replay_fork_last_msg_id = None;
    }

    pub(in crate::acp) fn record_replay_update(&mut self, child_gen: u64, kind: &str, update: &Value) -> bool {
        if self.child_gen != child_gen || !self.running || !self.replaying_history {
            return false;
        }
        self.last_activity_ms = now_ms();
        let update_ts = crate::acp_history_replay::extract_update_timestamp_ms(update);
        match kind {
            "user_message_chunk" => {
                if self.replay_user_ts_ms.is_none() {
                    self.replay_user_ts_ms = update_ts;
                }
                let text = extract_content_text(update.get("content"));
                if !text.is_empty() && self.replay_user_buf.len() < MAX_TEXT_FIELD_BYTES {
                    self.replay_user_buf.push_str(&text);
                }
                true
            }
            "agent_message_chunk" => {
                self.flush_replay_user_buf();
                if let Some(mid) = update
                    .get("messageId")
                    .or_else(|| update.get("message_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                {
                    self.replay_fork_last_msg_id = Some(mid.to_string());
                }
                let text = extract_content_text(update.get("content"));
                if !text.is_empty() {
                    let tid = self.replay_active_turn_id.clone();
                    let mut ev = json!({
                        "type": "agent_message_chunk",
                        "turn_id": tid,
                        "text": truncate_str(&text, MAX_TEXT_FIELD_BYTES),
                        "replayed": true,
                    });
                    if let Some(ts) = update_ts {
                        crate::acp_history_replay::stamp_replay_event_ts(&mut ev, ts);
                    }
                    self.push_replay_event(ev);
                }
                true
            }
            "agent_thought_chunk" => {
                self.flush_replay_user_buf();
                if let Some(mid) = update
                    .get("messageId")
                    .or_else(|| update.get("message_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                {
                    self.replay_fork_last_msg_id = Some(mid.to_string());
                }
                let text = extract_content_text(update.get("content"));
                if !text.is_empty() {
                    let tid = self.replay_active_turn_id.clone();
                    let mut ev = json!({
                        "type": "agent_thought_chunk",
                        "turn_id": tid,
                        "text": truncate_str(&text, MAX_TEXT_FIELD_BYTES),
                        "replayed": true,
                    });
                    if let Some(ts) = update_ts {
                        crate::acp_history_replay::stamp_replay_event_ts(&mut ev, ts);
                    }
                    self.push_replay_event(ev);
                }
                true
            }
            "tool_call" => {
                self.flush_replay_user_buf();
                let tid = self.replay_active_turn_id.clone();
                let mut ev = normalize_tool_call_event("tool_call", &tid, update);
                if let Some(ts) = update_ts {
                    crate::acp_history_replay::stamp_replay_event_ts(&mut ev, ts);
                }
                self.push_replay_event(ev);
                true
            }
            "tool_call_update" => {
                self.flush_replay_user_buf();
                let tid = self.replay_active_turn_id.clone();
                let mut ev = normalize_tool_call_event("tool_call_update", &tid, update);
                if let Some(ts) = update_ts {
                    crate::acp_history_replay::stamp_replay_event_ts(&mut ev, ts);
                }
                self.push_replay_event(ev);
                true
            }
            _ => false,
        }
    }

    fn trigger_resync_all(&mut self) {
        let wake_bytes = Arc::new(AcpWireEvent::new(0, json!({ "type": "resync_required" })).encode());
        self.subscribers.retain(|entry| {
            if !entry.viewer_tx.is_closed() {
                entry.resync_needed.store(true, Ordering::Release);
                let _ = entry.sub_tx.try_send(wake_bytes.clone());
                return true;
            }
            entry.abort_handle.abort();
            false
        });
    }

    pub(in crate::acp) fn apply_agent_synced_name(&mut self, raw: &str) -> Option<String> {
        let clean = sanitize_historical_session_title(raw, 120);
        if clean.is_empty() {
            return None;
        }
        self.synced_session_name = Some(clean.clone());
        self.last_agent_synced_name = Some(clean.clone());
        self.pending_agent_rename = None;
        self.synced_session_name_rev = self.synced_session_name_rev.saturating_add(1);
        if let Some(Value::Object(ref mut map)) = self.ready_event {
            map.insert("session_name".into(), Value::String(clean.clone()));
        }
        Some(clean)
    }

    pub(in crate::acp) fn commit_loaded_session(&mut self, commit: LoadedSessionCommit) {
        let LoadedSessionCommit {
            resolved_sid,
            target_cwd,
            ready_override,
            meta,
            replayed_events,
            was_fork,
            preserve_history,
            fork_parent,
            silent,
            new_epoch,
            synced_name,
        } = commit;
        if silent && preserve_history && replayed_events.is_empty() {
            return;
        }
        self.cwd = target_cwd.clone();
        self.previous_conversation = None;
        self.unprompted_local = false;
        self.acp_session_id = Some(resolved_sid.clone());
        self.flush_text();
        self.history_epoch = new_epoch;
        self.restored_history = None;
        if !preserve_history {
            self.history.clear();
            self.history_bytes = 0;
            if let Some((fp, ancestors)) = fork_parent {
                self.next_seq = fp.cutoff_seq.saturating_add(1).max(1);
                self.fork_parent = Some(fp);
                self.fork_ancestors = ancestors;
            } else {
                self.next_seq = 1;
                self.fork_parent = None;
                self.fork_ancestors.clear();
            }
            if let Some(archive) = self.history_archive.as_mut() {
                archive.reset_with_events(&[]);
            }
        }
        self.latest_plan = None;
        self.latest_usage = None;
        self.active_goal = None;
        self.startup_model_target = None;
        self.pending_model_id = None;
        self.turn_active = false;
        self.active_turn_id = None;
        self.prompt_dispatch = None;
        // AIR may have sent the new session's children during session/load.
        let mut children = std::mem::take(&mut self.subagents);
        children.retain(|row| row["root"] == resolved_sid);
        self.clear_background_tasks();
        self.subagents = children;
        self.last_rewind_cursor_id = None;
        self.fork_edit_current_turn_msg_id = None;
        if self.replay_fork_user_turns > 0 {
            self.fork_edit_user_turns = self.replay_fork_user_turns;
            self.fork_edit_prev_point = self.replay_fork_prev_point.take();
            self.fork_edit_last_completed_msg_id = self.replay_fork_last_msg_id.take();
            self.replay_fork_user_turns = 0;
        } else if !preserve_history {
            self.fork_edit_user_turns = 0;
            self.fork_edit_prev_point = None;
            self.fork_edit_last_completed_msg_id = None;
        }
        self.running = true;
        self.exit_emitted = false;
        self.exit_code = None;
        self.explicit_kill = false;
        self.turn_cancelled = false;
        self.agent_state = "idle".into();
        self.sleeping = false;
        self.activity_completed_unread = false;
        self.omt_name_pinned = false;

        if let Some(modes_obj) = meta.get("modes")
            && let Some(cm) = modes_obj
                .get("currentModeId")
                .or_else(|| modes_obj.get("current_mode_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            self.latest_mode = Some(cm.to_string());
        }
        if let Some(cfg_opts) = meta
            .get("configOptions")
            .or_else(|| meta.get("config_options"))
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
        {
            self.latest_config_options = Some(cfg_opts.clone());
        }
        if let Some(models_obj) = meta.get("models") {
            if let Some(cm) = models_obj
                .get("currentModelId")
                .or_else(|| models_obj.get("current_model_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.selected_model_id = Some(cm.to_string());
            }
            self.latest_models = Some(models_obj.clone());
        }
        let latest_models_snapshot = self.latest_models.clone();
        let latest_config_snapshot = self.latest_config_options.clone();
        if let Some(ready) = ready_override {
            self.ready_event = Some(ready);
        } else if let Some(Value::Object(ref mut map)) = self.ready_event {
            map.insert("acp_session_id".into(), Value::String(resolved_sid.clone()));
            map.insert("cwd".into(), Value::String(target_cwd.clone()));
            if let Some(m) = latest_models_snapshot {
                map.insert("models".into(), m);
            }
            if let Some(c) = latest_config_snapshot {
                map.insert("config_options".into(), c);
            }
        }
        if let Some(title) = synced_name.as_deref() {
            self.apply_agent_synced_name(title);
        }

        let now = now_ms();
        for mut ev in replayed_events {
            let ev_ts = crate::acp_history_replay::take_replay_event_wire_ts(&mut ev).unwrap_or(0);
            let bounded = enforce_wire_event_budget(ev, MAX_WIRE_EVENT_BYTES);
            let seq = self.next_seq;
            self.next_seq += 1;
            let wire = AcpWireEvent {
                v: 1,
                seq,
                ts: ev_ts,
                event: bounded,
            };
            let encoded = wire.encode();
            let bytes = encoded.len();
            if let Some(archive) = self.history_archive.as_mut() {
                archive.append_encoded(seq, &encoded);
            }
            self.history_bytes += bytes;
            self.history.push_back((Arc::new(wire), bytes));
        }
        if !silent {
            let notice_event = if was_fork && (preserve_history || self.fork_parent.is_some()) {
                fork_boundary_notice_event(if preserve_history {
                    None
                } else {
                    self.fork_parent.as_ref()
                })
            } else {
                json!({
                    "type": "system_notice",
                    "text": if was_fork {
                        format!("Forked historical session into {resolved_sid} ({target_cwd}).")
                    } else {
                        format!("Loaded historical session {resolved_sid} ({target_cwd}).")
                    },
                })
            };
            let notice = AcpWireEvent {
                v: 1,
                seq: self.next_seq,
                ts: now,
                event: notice_event,
            };
            self.next_seq += 1;
            let notice_encoded = notice.encode();
            let nb = notice_encoded.len();
            if let Some(archive) = self.history_archive.as_mut() {
                archive.append_encoded(notice.seq, &notice_encoded);
            }
            self.history_bytes += nb;
            self.history.push_back((Arc::new(notice), nb));
        }
        while self.history.len() > MAX_HISTORY_EVENTS || self.history_bytes > MAX_HISTORY_BYTES {
            if let Some((_, bytes)) = self.history.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }
        self.trigger_resync_all();
    }

    pub(in crate::acp) fn begin_respawn_child(&mut self) -> Option<(Arc<crate::llm_proxy::LlmProxy>, String)> {
        self.running = true;
        self.exit_emitted = false;
        self.exit_code = None;
        self.explicit_kill = false;
        self.resuming = false;
        self.sleeping = true;
        self.pid = 0;
        self.child_gen = self.child_gen.saturating_add(1);
        self.clear_background_tasks();
        self.child_settings = ChildSettings::default();
        self.agent_state = "resuming".into();
        self.active_lease.take()
    }

    pub(in crate::acp) fn reset_child_settings(&mut self) {
        self.child_settings = ChildSettings::default();
    }

    pub(in crate::acp) fn rollback_to_sleeping(&mut self, prev_cwd: String, prev_acp_sid: Option<String>) {
        self.cwd = prev_cwd;
        self.acp_session_id = prev_acp_sid;
        self.sleeping = true;
        self.agent_state = "sleeping".into();
    }

    pub(in crate::acp) fn rollback_to_exited(
        &mut self,
        prev_cwd: String,
        prev_acp_sid: Option<String>,
        prev_exit_code: Option<i32>,
        prev_explicit_kill: bool,
    ) {
        self.cwd = prev_cwd;
        self.acp_session_id = prev_acp_sid;
        self.running = false;
        self.sleeping = false;
        self.resuming = false;
        self.pid = 0;
        self.exit_emitted = true;
        self.exit_code = prev_exit_code;
        self.explicit_kill = prev_explicit_kill;
        self.agent_state = "exited".into();
    }

    pub(in crate::acp) fn commit_cwd_sleeping(&mut self, target_cwd: String) {
        self.cwd = target_cwd.clone();
        if let Some(Value::Object(ref mut map)) = self.ready_event {
            map.insert("cwd".into(), Value::String(target_cwd));
        }
    }

    pub(in crate::acp) fn commit_cwd_live(&mut self, target_cwd: String, new_sid: String, ready_ev: Value) {
        let switched_sid = self.acp_session_id.as_deref() != Some(new_sid.as_str());
        self.cwd = target_cwd;
        self.acp_session_id = Some(new_sid);
        self.ready_event = Some(ready_ev);
        self.startup_model_target = None;
        self.pending_model_id = None;
        self.sleeping = false;
        self.agent_state = "idle".into();
        if switched_sid {
            self.last_rewind_cursor_id = None;
            self.fork_edit_user_turns = 0;
            self.fork_edit_prev_point = None;
            self.fork_edit_last_completed_msg_id = None;
            self.fork_edit_current_turn_msg_id = None;
        }
    }

    pub(in crate::acp) fn commit_respawn_child_caps(&mut self, caps: RespawnCaps) {
        let RespawnCaps {
            new_lease,
            new_proxy_env,
            supports_load,
            supports_list,
            supports_fork,
            prompt_caps,
            current_mode,
            config_options,
            models_obj,
        } = caps;
        self.active_lease = new_lease;
        self.active_proxy_env = new_proxy_env;
        self.supports_load_session = supports_load;
        self.supports_list_sessions = supports_list;
        self.supports_fork_session = supports_fork;
        if prompt_caps.is_some() {
            self.prompt_capabilities = prompt_caps;
        }
        if !current_mode.is_empty() {
            self.latest_mode = Some(current_mode);
        }
        if config_options.as_array().is_some_and(|a| !a.is_empty()) {
            self.latest_config_options = Some(config_options);
        }
        if models_obj.is_some() {
            self.latest_models = models_obj;
        }
    }
}
