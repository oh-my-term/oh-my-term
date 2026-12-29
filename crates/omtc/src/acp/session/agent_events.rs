use super::*;

fn claude_background_turn_id(agent_id: &str, update: &Value) -> Option<String> {
    if agent_id != "claude" {
        return None;
    }
    let id = update
        .pointer("/_meta/omtBackground")
        .and_then(Value::as_str)?;
    (id.len() == 36 && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
        .then(|| format!("background-{id}"))
}

/// ACP `session/update` params carry the target session id; when present it
/// must match the session currently held by this process. Missing ids remain
/// accepted for compatibility with older agents/preloads.
fn session_update_matches_locked(params: &Value, st: &SessionState) -> bool {
    match params.get("sessionId") {
        None | Some(Value::Null) => true,
        Some(Value::String(sid)) => st.acp_session_id.as_deref() == Some(sid.as_str()),
        Some(_) => false,
    }
}

impl AcpSession {
    pub(in crate::acp) async fn run_stdout_loop(
        self: Arc<Self>,
        stdout: tokio::process::ChildStdout,
        my_gen: u64,
        routed_model: Option<String>,
    ) {
        // Lines::next_line is cancellation-safe even with a partial JSON line.
        let mut lines = BufReader::new(stdout).lines();
        loop {
            let deadline = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.child_gen != my_gen { break; }
                st.pending_text.as_ref().map(|batch| batch.deadline)
            };
            let next = if let Some(deadline) = deadline {
                match tokio::time::timeout_at(deadline, lines.next_line()).await {
                    Ok(next) => next,
                    Err(_) => {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen == my_gen { st.flush_text(); }
                        continue;
                    }
                }
            } else {
                lines.next_line().await
            };
            match next {
                Ok(None) => break,
                Ok(Some(line)) => {
                    if self.state.lock().unwrap_or_else(|e| e.into_inner()).child_gen != my_gen {
                        break;
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(mut msg) = serde_json::from_str::<Value>(trimmed) else {
                        tracing::debug!(
                            sid = %self.id,
                            "ignoring non-JSON ACP stdout line: {}",
                            truncate_str(trimmed, 200)
                        );
                        continue;
                    };
                    if let Some(model) = &routed_model {
                        project_routed_model(&mut msg, model);
                    }
                    self.handle_agent_message(msg, my_gen);
                }
                Err(err) => {
                    tracing::debug!(sid = %self.id, %err, "ACP stdout read ended");
                    break;
                }
            }
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen == my_gen { st.flush_text(); }
        }
        // Only fail RPCs belonging to `my_gen` so a late EOF from a sleeping/old
        // child never cancels a newly resumed child's `initialize`/`session/load`.
        let mut stale = Vec::new();
        {
            let mut map = self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<u64> = map
                .iter()
                .filter(|(_, pending)| pending.child_gen == my_gen)
                .map(|(k, _)| *k)
                .collect();
            for k in keys {
                if let Some(pending) = map.remove(&k) {
                    stale.push(pending.response);
                }
            }
        }
        for tx in stale {
            let _ = tx.send(Err(json!({ "message": "ACP agent stdout closed" })));
        }
    }

    fn handle_agent_message(self: &Arc<Self>, msg: Value, my_gen: u64) {
        let has_method = msg.get("method").and_then(Value::as_str).is_some();
        let has_id = msg.get("id").is_some() && !msg.get("id").unwrap().is_null();

        // A prompt reply wakes the turn-completion task, which must already
        // see the final text for inline error detection and automatic retry.
        if has_id {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen != my_gen { return; }
            st.flush_text();
        }

        if !has_method && has_id {
            if let Some(id_u64) = msg.get("id").and_then(Value::as_u64) {
                let pending = {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen != my_gen {
                        return;
                    }
                    let mut map = self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner());
                    if map.get(&id_u64).is_some_and(|pending| pending.child_gen == my_gen) {
                        map.remove(&id_u64)
                    } else {
                        None
                    }
                };
                if let Some(pending) = pending {
                    if let Some(err) = msg.get("error") {
                        if !matches!(pending.settings, SettingsReply::Other) {
                            self.handle_settings_message(my_gen, None, Some((id_u64, &pending.settings)));
                        }
                        let _ = pending.response.send(Err(err.clone()));
                    } else {
                        let result = msg.get("result").cloned().unwrap_or(Value::Null);
                        if !matches!(pending.settings, SettingsReply::Other) {
                            self.handle_settings_message(my_gen, Some(&result), Some((id_u64, &pending.settings)));
                        }
                        let _ = pending.response.send(Ok(result));
                    }
                }
            }
            return;
        }

        if has_method && !has_id {
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            if method == "session/update" {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                self.handle_session_update(params, my_gen);
            } else if method == "quota/status_update" {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let session = self.clone();
                tokio::spawn(async move {
                    session.handle_acp_quota_status_update(params, my_gen).await;
                });
            }
            return;
        }

        if has_method && has_id {
            let method = msg
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let perm_scope = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .permission_scope_for_request(my_gen);
            let session = self.clone();
            tokio::spawn(async move {
                session
                    .handle_reverse_rpc(id, &method, params, my_gen, perm_scope)
                    .await;
            });
        }
    }

    pub(in crate::acp) fn merge_usage_payload(&self, payload: &Value, is_turn_delta: bool, turn_id: Option<&str>) -> Option<Value> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.routed_usage().or_else(|| st.merge_usage_payload(payload, is_turn_delta, turn_id))
    }

    fn handle_settings_message(
        self: &Arc<Self>,
        child_gen: u64,
        payload: Option<&Value>,
        reply: Option<(u64, &SettingsReply)>,
    ) {
        let (changed, unblocked) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen != child_gen || !st.running {
                return;
            }
            let was_blocked = st.child_settings.pending_write.is_some()
                || st.prompt_permission_blocked(&self.agent_id)
                || st.check_prompt_model(&self.agent_id).is_err();
            if let Some((id, _)) = reply {
                st.child_settings.pending_write.take_if(|(pending, _, _)| *pending == id);
            }
            let changed = payload.is_some_and(|payload| {
                st.record_agent_settings(&self.agent_id, payload, reply.map(|(_, settings)| settings))
            });
            (changed, was_blocked && st.child_settings.pending_write.is_none()
                && !st.prompt_permission_blocked(&self.agent_id)
                && st.check_prompt_model(&self.agent_id).is_ok())
        };
        self.dispatch_changed.notify_one();
        if changed && let Err(err) = self.persist_to_disk() {
            tracing::warn!(sid = %self.id, %err, "could not persist ACP settings update");
        }
        if unblocked {
            self.drain_next_queued_prompt();
        }
    }

    pub(in crate::acp) fn handle_session_update(self: &Arc<Self>, params: Value, my_gen: u64) {
        let update = params.get("update").unwrap_or(&params);
        let kind = update
            .get("sessionUpdate")
            .or_else(|| update.get("session_update"))
            .and_then(Value::as_str)
            .unwrap_or("");

        if self.agent_id == "codex" || self.agent_id == "claude" {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen != my_gen {
                return;
            }
            if (self.agent_id == "codex" || st.supports_native_subagents)
                && st.route_subagent(&params, update, kind)
            {
                return;
            }
        }

        // Native async task lifecycle from `@agentclientprotocol/claude-agent-acp`
        // and `@agentclientprotocol/codex-acp` (`asyncTasks` AIR capability): map
        // onto the background task tracker so the Tasks panel and
        // `_session/async_task/stop` work identically without polluting chat history.
        if (self.agent_id == "claude" || self.agent_id == "codex")
            && matches!(
                kind,
                "async_task_spawned" | "async_task_progress" | "async_task_state_update"
            )
        {
            if let Some(task_id) = update
                .get("asyncTaskId")
                .or_else(|| update.get("async_task_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256)
            {
                let raw_state = if kind == "async_task_spawned" {
                    "started"
                } else if kind == "async_task_progress" {
                    "started"
                } else {
                    match update
                        .get("state")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "running" | "paused" | "started" => "started",
                        "completed" | "done" => "completed",
                        "failed" | "error" => "failed",
                        "stopped" | "cancelled" | "canceled" | "killed" => "stopped",
                        _ => "",
                    }
                };
                if !raw_state.is_empty() {
                    let mut mapped = serde_json::Map::new();
                    mapped.insert("task_id".into(), json!(task_id));
                    mapped.insert("state".into(), json!(raw_state));
                    mapped.insert("native_async".into(), json!(true));
                    if let Some(can_stop) = update.get("canStop").and_then(Value::as_bool) {
                        mapped.insert("can_stop".into(), json!(can_stop));
                    } else if kind == "async_task_spawned" {
                        mapped.insert("can_stop".into(), json!(true));
                    }
                    if let Some(desc) = update
                        .get("description")
                        .or_else(|| update.get("name"))
                        .and_then(Value::as_str)
                    {
                        mapped.insert("description".into(), json!(desc));
                    }
                    if let Some(summary) = update.get("summary").and_then(Value::as_str) {
                        mapped.insert("summary".into(), json!(summary));
                    }
                    if let Some(kind_str) = update
                        .get("taskType")
                        .or_else(|| update.get("task_type"))
                        .and_then(Value::as_str)
                    {
                        mapped.insert("kind".into(), json!(kind_str));
                    }
                    if let Some(tcid) = update
                        .get("toolCallId")
                        .or_else(|| update.get("tool_call_id"))
                        .and_then(Value::as_str)
                    {
                        mapped.insert("tool_call_id".into(), json!(tcid));
                    }
                    let mapped_val = Value::Object(mapped);
                    let (orphaned, edit_cap_event) = {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen == my_gen
                            && st.running
                            && !st.sleeping
                            && !st.resuming
                            && !st.deleted
                            && !st.suppress_replay_updates
                            && !st.replaying_history
                            && session_update_matches_locked(&params, &st)
                        {
                            let prev_mode = st.edit_last_message_mode();
                            let perms = st.update_claude_task(my_gen, &mapped_val, task_id, raw_state);
                            let cap_ev = (st.edit_last_message_mode() != prev_mode)
                                .then(|| st.edit_capability_event());
                            (perms, cap_ev)
                        } else {
                            (Vec::new(), None)
                        }
                    };
                    if let Some(ev) = edit_cap_event {
                        self.emit_event(ev);
                    }
                    for perm in orphaned {
                        let _ = perm.tx.send(PermissionDecision::Cancelled);
                    }
                }
            }
            return;
        }

        if self.agent_id == "claude" && let Some(model) = update.pointer("/_meta/omtResponseModel").and_then(Value::as_str) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen == my_gen && st.turn_active && st.provider_id.is_none()
                && !st.replaying_history && !st.suppress_replay_updates
                && session_update_matches_locked(&params, &st) && model.len() <= 128
            {
                st.emit_event(json!({"type":"response_model","model_id":model}));
            }
            return;
        }
        if self.agent_id == "claude"
            && let Some(uuid) = update.pointer("/_meta/omtAssistantUuid").and_then(Value::as_str)
        {
            let uuid = uuid.trim();
            if !uuid.is_empty() && uuid.len() <= 128 {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.child_gen == my_gen
                    && st.turn_active
                    && !st.replaying_history
                    && !st.suppress_replay_updates
                    && session_update_matches_locked(&params, &st)
                {
                    st.fork_edit_current_turn_msg_id = Some(uuid.to_string());
                }
            }
            return;
        }

        // Internal task lifecycle from the Claude preload, carried on a legal
        // ACP sessionUpdate type plus `_meta`. Intercept before history
        // replay/emission so it never pollutes conversation history.
        if let Some(bg_turn) = update.pointer("/_meta/omtBackgroundTurn") {
            if self.agent_id == "claude"
                && let (Some(turn_id), Some(state)) = (
                    bg_turn.get("turn_id").and_then(Value::as_str),
                    bg_turn.get("state").and_then(Value::as_str),
                )
            {
                let orphaned = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen == my_gen
                        && st.running
                        && !st.sleeping
                        && !st.resuming
                        && !st.deleted
                        && !st.suppress_replay_updates
                        && !st.replaying_history
                        && session_update_matches_locked(&params, &st)
                    {
                        st.update_claude_background_turn(my_gen, turn_id, state)
                    } else {
                        Vec::new()
                    }
                };
                for perm in orphaned {
                    let _ = perm.tx.send(PermissionDecision::Cancelled);
                }
            }
            return;
        }
        if let Some(task) = update.pointer("/_meta/omtBackgroundTask") {
            if self.agent_id == "claude"
                && let (Some(task_id), Some(state)) = (
                    task.get("task_id").and_then(Value::as_str),
                    task.get("state").and_then(Value::as_str),
                )
            {
                let (orphaned, edit_cap_event) = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen == my_gen
                        && st.running
                        && !st.sleeping
                        && !st.resuming
                        && !st.deleted
                        && !st.suppress_replay_updates
                        && !st.replaying_history
                        && session_update_matches_locked(&params, &st)
                    {
                        let prev_mode = st.edit_last_message_mode();
                        let perms = st.update_claude_task(my_gen, task, task_id, state);
                        let cap_ev = (st.edit_last_message_mode() != prev_mode)
                            .then(|| st.edit_capability_event());
                        (perms, cap_ev)
                    } else {
                        (Vec::new(), None)
                    }
                };
                if let Some(ev) = edit_cap_event {
                    self.emit_event(ev);
                }
                for perm in orphaned {
                    let _ = perm.tx.send(PermissionDecision::Cancelled);
                }
            }
            return;
        }

        if matches!(
            kind,
            "config_option_update" | "current_mode_update" | "current_model_update" | "model_update"
        ) {
            self.handle_settings_message(my_gen, Some(update), None);
            return;
        }
        if kind == "cursor_update" {
            let cursor_id = update
                .get("cursorId")
                .or_else(|| update.get("cursor_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let has_rewind = update
                .get("capabilities")
                .and_then(|c| c.get("rewind"))
                .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
            if let Some(cid) = cursor_id
                && has_rewind
                && !cid.starts_with("after:")
            {
                let cap_ev = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen == my_gen && st.running {
                        let prev = st.edit_last_message_mode();
                        st.last_rewind_cursor_id = Some(cid.to_string());
                        (st.edit_last_message_mode() != prev).then(|| st.edit_capability_event())
                    } else {
                        None
                    }
                };
                if let Some(ev) = cap_ev {
                    self.emit_event(ev);
                }
            }
            return;
        }
        if kind == "session_info_update" {
            let goal_update = parse_air_goal_update(update);
            let title_update = extract_agent_session_title(update);
            let codex_status = (self.agent_id == "codex")
                .then(|| parse_codex_thread_status(update))
                .flatten();
            if goal_update.is_some() || title_update.is_some() || codex_status.is_some() {
                let (goal_updated, synced_title, status_notify, status_persist, status_drain) = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen == my_gen && st.running {
                        let g = if let Some(goal) = goal_update {
                            st.set_active_goal(goal);
                            true
                        } else {
                            false
                        };
                        let t = if st.omt_name_pinned {
                            None
                        } else {
                            title_update
                                .as_deref()
                                .filter(|t| st.synced_session_name.as_deref() != Some(*t))
                                .and_then(|t| st.apply_agent_synced_name(t))
                        };
                        let mut notify = false;
                        let mut persist = false;
                        let mut drain = false;
                        if let Some(status) = codex_status
                            && !st.sleeping
                            && !st.resuming
                            && !st.replaying_history
                            && !st.suppress_replay_updates
                            && session_update_matches_locked(&params, &st)
                        {
                            match status {
                                CodexThreadStatus::Active => {
                                    st.codex_thread_active = true;
                                    st.last_activity_ms = now_ms();
                                    if !st.turn_active {
                                        st.autonomous_turn_active = true;
                                        if st.pending_permissions.is_empty() && st.agent_state == "idle" {
                                            let next = if st.running_tool_ids.is_empty() {
                                                "thinking"
                                            } else {
                                                "running_tool"
                                            };
                                            st.agent_state = next.into();
                                            st.activity_completed_unread = false;
                                            st.emit_event(json!({"type": "agent_status", "state": next}));
                                            notify = true;
                                        }
                                    }
                                }
                                CodexThreadStatus::Idle | CodexThreadStatus::Other => {
                                    st.codex_thread_active = false;
                                    if st.autonomous_turn_active {
                                        st.autonomous_turn_active = false;
                                        st.running_tool_ids.clear();
                                        st.flush_text();
                                        if !st.turn_active
                                            && st.pending_permissions.is_empty()
                                            && matches!(st.agent_state.as_str(), "thinking" | "running_tool")
                                        {
                                            st.agent_state = "idle".into();
                                            st.activity_completed_unread = true;
                                            st.last_activity_ms = now_ms();
                                            st.emit_event(json!({"type": "agent_status", "state": "idle"}));
                                            notify = true;
                                            persist = true;
                                            drain = true;
                                        }
                                    }
                                }
                            }
                        }
                        (g, t, notify, persist, drain)
                    } else {
                        (false, None, false, false, false)
                    }
                };
                if let Some(ref title) = synced_title {
                    self.emit_event(json!({
                        "type": "session_name_update",
                        "name": title,
                    }));
                    self.notify_catalog();
                } else if status_notify {
                    self.notify_catalog();
                }
                if goal_updated {
                    self.goal_changed.notify_waiters();
                }
                if goal_updated || synced_title.is_some() || status_persist {
                    let _ = self.persist_to_disk();
                }
                if status_drain {
                    self.drain_next_queued_prompt();
                }
                return;
            }
        }
        // Claude's autonomous reply after a background task completes arrives
        // outside any user turn. Forward it immediately as its own background
        // turn, refresh idle activity, and never route it through foreground
        // dispatch state. Intercept before history replay so replayed or
        // cross-session events can never leak into the current session.
        if kind == "agent_message_chunk"
            && let Some(turn_id) = claude_background_turn_id(&self.agent_id, update)
        {
            let text = extract_content_text(update.get("content"));
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen == my_gen
                && session_update_matches_locked(&params, &st)
                && st.running
                && !st.sleeping
                && !st.resuming
                && !st.deleted
                && !st.suppress_replay_updates
                && !st.replaying_history
            {
                st.note_background_activity();
                st.queue_text("agent_message_chunk", turn_id, text);
            }
            return;
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.record_replay_update(my_gen, kind, update) {
                return;
            }
        }

        let commands = (kind == "available_commands_update").then(|| {
            let commands = update
                .get("availableCommands")
                .or_else(|| update.get("available_commands"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(200)
                .filter_map(|command| {
                    let name = command["name"].as_str()?;
                    let desc = command["description"].as_str().unwrap_or_default();
                    let hint = command["input"]["hint"].as_str().unwrap_or_default();
                    Some(json!({
                        "name": truncate_str(name, 128),
                        "description": truncate_str(desc, 512),
                        "input_hint": truncate_str(hint, 256),
                    }))
                })
                .collect();
            Value::Array(commands)
        });
        let (turn_id, orphaned_perms, promoted_autonomous) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(turn_id) = st.record_session_update(my_gen, commands) else {
                return;
            };
            // If Codex started an autonomous turn (e.g. native Goal runner) right
            // as the previous user turn completed, threadStatus=active may have
            // arrived before complete_turn set turn_active=false. Promote back to
            // active as soon as live autonomous turn events arrive.
            let mut promoted = false;
            if self.agent_id == "codex"
                && !st.turn_active
                && !st.autonomous_turn_active
                && st.codex_thread_active
                && st.pending_permissions.is_empty()
                && st.agent_state == "idle"
                && matches!(
                    kind,
                    "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update"
                )
            {
                st.autonomous_turn_active = true;
                promoted = true;
            }
            let orphaned_perms = if matches!(kind, "tool_call" | "tool_call_update")
                && st.record_tool_lifecycle(my_gen, update)
            {
                st.drain_orphaned_background_permissions()
            } else {
                Vec::new()
            };
            if promoted {
                let next = if st.running_tool_ids.is_empty() {
                    "thinking"
                } else {
                    "running_tool"
                };
                st.agent_state = next.into();
                st.activity_completed_unread = false;
                st.emit_event(json!({"type": "agent_status", "state": next}));
            }
            match kind {
                "agent_message_chunk" | "agent_thought_chunk" => {
                    if is_antigravity(&self.agent_id)
                        && st.turn_active
                        && let Some(mid) = update
                            .get("messageId")
                            .or_else(|| update.get("message_id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && s.len() <= 256)
                    {
                        st.fork_edit_current_turn_msg_id = Some(mid.to_string());
                    }
                    let kind = if kind == "agent_message_chunk" {
                        "agent_message_chunk"
                    } else {
                        "agent_thought_chunk"
                    };
                    st.queue_text(kind, turn_id, extract_content_text(update.get("content")));
                    drop(st);
                    if promoted {
                        self.notify_catalog();
                    }
                    return;
                }
                _ => st.flush_text(),
            }
            (turn_id, orphaned_perms, promoted)
        };
        if promoted_autonomous {
            self.notify_catalog();
        }
        for perm in orphaned_perms {
            let _ = perm.tx.send(PermissionDecision::Cancelled);
        }

        match kind {
            "user_message_chunk" => {}
            "tool_call" | "tool_call_update" => {
                let ev = normalize_tool_call_event(kind, &turn_id, update);
                self.emit_event(ev);
                let changed = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if (!st.turn_active && !st.autonomous_turn_active)
                        || st.child_gen != my_gen
                        || !st.pending_permissions.is_empty()
                    {
                        return;
                    }
                    // A tool finishing does not imply all parallel calls are done.
                    let next = if st.running_tool_ids.is_empty() { "thinking" } else { "running_tool" };
                    if st.agent_state == next {
                        false
                    } else {
                        st.agent_state = next.into();
                        st.emit_event(json!({"type":"agent_status", "state":next}));
                        true
                    }
                };
                if changed { self.notify_catalog(); }
            }
            "plan" => {
                let entries = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .take(100)
                            .map(|e| {
                                json!({
                                    "content": truncate_str(e.get("content").and_then(Value::as_str).unwrap_or(""), 1024),
                                    "priority": e.get("priority").and_then(Value::as_str).unwrap_or("medium"),
                                    "status": e.get("status").and_then(Value::as_str).unwrap_or("pending"),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let plan_ev = json!({
                    "type": "plan",
                    "turn_id": turn_id,
                    "entries": entries,
                });
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.latest_plan = Some(plan_ev.clone());
                }
                self.emit_event(plan_ev);
            }
            "usage_update" => {
                if let Some(usage_ev) = self.merge_usage_payload(update, false, None) {
                    self.emit_event(usage_ev);
                }
            }
            _ => {
                tracing::debug!(sid = %self.id, %kind, "unhandled ACP sessionUpdate variant");
            }
        }
    }
}
