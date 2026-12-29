use super::*;

impl SessionState {
    pub(in crate::acp) fn side_question_context(&self) -> Value {
        let mut messages = Vec::new();
        let mut remaining = 32768;
        for (item, _) in self.history.iter().rev() {
            let event = &item.event;
            let role = match event["type"].as_str() {
                Some("user_message") => "user",
                Some("agent_message_chunk") => "assistant",
                _ => continue,
            };
            let Some(text) = event["text"].as_str() else { continue };
            let text = truncate_str(text, remaining);
            remaining = remaining.saturating_sub(text.len());
            messages.push((role, text));
            if remaining == 0 { break; }
        }
        messages.reverse();
        let plan: Vec<_> = self.latest_plan.as_ref()
            .and_then(|plan| plan["entries"].as_array()).into_iter().flatten().take(32)
            .filter_map(|e| Some((e["status"].as_str()?, truncate_str(e["content"].as_str()?, 512))))
            .collect();
        json!({
            "messages": messages,
            "plan": plan,
            "goal": self.active_goal.as_ref().map(|goal| truncate_str(&goal.objective, 4096)),
        })
    }
}

impl AcpSession {
    pub(in crate::acp) fn try_preclaim_provider_switch(&self) -> bool {
        self.try_preclaim_session_switch(false)
    }

    pub(in crate::acp) fn try_preclaim_session_switch(&self, allow_exited: bool) -> bool {
        let precheck = {
            let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.deleted {
                Err("Agent session has been deleted.")
            } else if !st.running && !allow_exited {
                Err("Agent session has exited.")
            } else if st.provider_switching {
                Err("LLM provider switch is already in progress.")
            } else if st.turn_active {
                Err("Wait for the current turn to finish (or cancel it) before switching provider.")
            } else if !st.queued_prompts.is_empty() {
                Err("Wait for queued prompts to finish (or cancel them) before switching provider.")
            } else {
                st.provider_switching = true;
                Ok(())
            }
        };
        if let Err(msg) = precheck {
            self.emit_event(json!({
                "type": "turn_error",
                "message": msg,
            }));
            return false;
        }
        true
    }

    async fn side_question(&self, sid: &str, question: &str) -> Result<String, String> {
        if !self.is_claude_agent() || question.is_empty() || question.len() > 16384 {
            return Err("Expected a Claude side question of up to 16 KiB".into());
        }
        let ready = |st: &SessionState| st.check_side_question(sid);
        let (generation, params) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (generation, model) = st.begin_side_question(sid)?;
            (generation, json!({
                "sessionId": sid, "question": question, "model": model,
                "proxy": st.provider_id.is_some(), "context": st.side_question_context(),
            }))
        };
        let result = self.send_rpc_request_checked("_omt/btw", params,
            Some(Duration::from_secs(95)), generation, ready).await;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.record_background_task(generation, "side", "btw", "completed");
        result?["answer"].as_str().map(str::to_owned).ok_or_else(|| "No side answer".into())
    }

    pub(in crate::acp) fn parse_viewer_command(&self, raw: &str) -> Option<ViewerCommand> {
        serde_json::from_str(raw.trim())
            .inspect_err(
                |_| tracing::debug!(sid = %self.id, "ignoring malformed ACP viewer command"),
            )
            .ok()
    }

    pub(in crate::acp) async fn handle_viewer_command(
        self: &Arc<Self>,
        cmd: ViewerCommand,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
    ) {
        match cmd {
            ViewerCommand::AgentLogin { action, reply, resume_key } => {
                self.login_request(viewer_tx, action, reply, resume_key).await;
            }
            ViewerCommand::Prompt {
                text,
                attachments,
                delivery,
                client_req_id,
            } => {
                let trimmed = text.trim().to_string();
                let clean_attachments: Vec<AcpPromptAttachment> = attachments
                    .into_iter()
                    .take(MAX_ATTACHMENTS_PER_PROMPT)
                    .collect();
                let clean_req_id = client_req_id
                    .as_deref()
                    .map(|s| truncate_str(s.trim(), 64))
                    .filter(|s| !s.is_empty());
                if !trimmed.is_empty() || !clean_attachments.is_empty() {
                    if clean_attachments.is_empty()
                        && let Some(goal_cmd) = parse_goal_command(&trimmed)
                    {
                        self.handle_set_goal(goal_cmd, delivery.as_deref(), clean_req_id)
                            .await;
                    } else {
                        self.submit_prompt(trimmed, clean_attachments, delivery.as_deref(), clean_req_id)
                            .await;
                    }
                }
            }
            ViewerCommand::Cancel => {
                self.cancel_turn().await;
            }
            ViewerCommand::CancelQueued { queue_id } => {
                let result = self.commit_queue_mutation(false, |_, queue| {
                    Ok(queue.iter().position(|prompt| prompt.queue_id == queue_id)
                        .and_then(|position| queue.remove(position)))
                });
                if let Err(err) = result {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": format!("failed to persist queue cancellation: {err}"),
                    }));
                } else {
                    self.drain_next_queued_prompt();
                }
            }
            ViewerCommand::InterruptQueued { queue_id, turn_id, child_gen } => {
                self.cancel_active_turn(child_gen, turn_id, Some(&queue_id)).await;
            }
            ViewerCommand::SendQueuedNow { queue_id } => {
                self.promote_queued_prompt(&queue_id, false).await;
            }
            ViewerCommand::ResendQueued { queue_id } => {
                self.promote_queued_prompt(&queue_id, true).await;
            }
            ViewerCommand::Permission {
                request_id,
                option_id,
                cancelled,
            } => {
                self.resolve_permission(&request_id, option_id.as_deref(), cancelled);
            }
            ViewerCommand::SetMode { mode_id } => {
                let mode_guard = self.mode_lock.lock().await;
                let resume_guard = self.resume_lock.lock().await;
                let awake = match self.ensure_awake_locked(&mode_guard, &resume_guard, None, None).await {
                    Ok(pair) => Some(pair),
                    Err(err) => {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "message": err,
                        }));
                        None
                    }
                };
                if let Some((acp_sid, child_gen)) = awake {
                    let res = self
                        .send_rpc_request_checked(
                            "session/set_mode",
                            json!({ "sessionId": acp_sid, "modeId": mode_id }),
                            Some(RPC_TIMEOUT),
                            child_gen,
                            |_| Ok(()),
                        )
                        .await;
                    match res {
                        Ok(_) => {}
                        Err(err) => {
                            self.emit_event(json!({
                                "type": "turn_error",
                                "message": err,
                            }));
                        }
                    }
                }
            }
            ViewerCommand::SetModel { model_id } => {
                let model_id = truncate_str(model_id.trim(), 256);
                if model_id.is_empty() {
                    return;
                }
                // Serialize model changes against wake and provider switches under
                // the canonical lock order (mode_lock -> resume_lock).
                let mode_guard = self.mode_lock.lock().await;
                let resume_guard = self.resume_lock.lock().await;
                let target = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.select_model(&self.agent_id, &model_id)
                };
                match target {
                    ModelTarget::Rejected(msg) => {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "message": msg,
                        }));
                    }
                    ModelTarget::UpdatedSleeping => {
                        let _ = self.persist_to_disk();
                    }
                    ModelTarget::ApplyLive(prov_gen) => {
                        let awake = match self
                            .ensure_awake_locked(&mode_guard, &resume_guard, None, None)
                            .await
                        {
                            Ok(pair) => Some(pair),
                            Err(err) => {
                                self.emit_event(json!({
                                    "type": "turn_error",
                                    "message": err,
                                }));
                                None
                            }
                        };
                        if let Some((acp_sid, child_gen)) = awake {
                            match self.apply_model_rpc(&acp_sid, child_gen, &model_id).await {
                                Ok(_) => {
                                    let actual = {
                                        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                                        (st.child_gen == child_gen && st.provider_gen == prov_gen)
                                            .then(|| st.child_settings.model.clone())
                                            .flatten()
                                    };
                                    if let Some(actual) = actual
                                        && !acp_model_matches(&self.agent_id, &model_id, &actual)
                                    {
                                        self.emit_event(json!({
                                            "type": "turn_error",
                                            "message": format!("Agent reported model '{actual}' instead of '{model_id}'"),
                                        }));
                                    }
                                }
                                Err(err) => {
                                    self.emit_event(json!({
                                        "type": "turn_error",
                                        "message": err,
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            ViewerCommand::SetProvider { provider_id } => {
                if !self.try_preclaim_provider_switch() {
                    return;
                }
                let session = self.clone();
                tokio::spawn(async move {
                    session.switch_provider(provider_id).await;
                });
            }
            ViewerCommand::SetConfig { config_id, value } => {
                let mode_guard = self.mode_lock.lock().await;
                let resume_guard = self.resume_lock.lock().await;
                let generation = {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.provider_switching {
                        Err(
                            "LLM provider switch in progress; wait for it to finish before changing config.",
                        )
                    } else if acp_is_model_config(&config_id, st.latest_config_options.as_ref())
                        && let Some(error) = value
                            .as_str()
                            .and_then(|model| st.proxy_catalog_model_error(&self.agent_id, model))
                    {
                        Err(error)
                    } else {
                        Ok(st.provider_gen)
                    }
                };
                match generation {
                    Ok(_) => {},
                    Err(error) => {
                        self.emit_event(json!({"type": "turn_error", "message": error}));
                        return;
                    }
                }
                let awake = match self
                    .ensure_awake_locked(&mode_guard, &resume_guard, None, None)
                    .await
                {
                    Ok(pair) => Some(pair),
                    Err(err) => {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "message": err,
                        }));
                        None
                    }
                };
                if let Some((acp_sid, child_gen)) = awake {
                    let (effective_id, effective_val) = {
                        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        resolve_config_option_write(
                            st.latest_config_options.as_ref(),
                            &config_id,
                            &value,
                        )
                    };
                    let res = self
                        .send_rpc_request_checked(
                            "session/set_config_option",
                            json!({
                                "sessionId": acp_sid,
                                "configId": effective_id,
                                "value": effective_val,
                            }),
                            Some(RPC_TIMEOUT),
                            child_gen,
                            |_| Ok(()),
                        )
                        .await;
                    match res {
                        Ok(reply) => {
                            let reply_opts = acp_config_options(&reply);
                            let confirmed = config_option(reply_opts, &effective_id).is_some_and(|opt| {
                                opt.get("currentValue")
                                    .or_else(|| opt.get("current_value"))
                                    .is_some_and(|v| !v.is_null())
                            });
                            if reply_opts.is_none() || (!confirmed && effective_val.is_string()) {
                                self.emit_event(json!({
                                    "type": "turn_error",
                                    "message": format!("Agent omitted the current value for config option '{effective_id}'"),
                                }));
                            }
                        }
                        Err(err) => {
                            self.emit_event(json!({
                                "type": "turn_error",
                                "message": err,
                            }));
                        }
                    }
                }
            }
            ViewerCommand::SetPermissionMode { mode } => {
                if let Some(parsed) = AcpPermissionMode::parse(&mode) {
                    // Serialize mode changes per session so concurrent viewers
                    // can never apply or roll back stale mode RPC replies out of order.
                    let _mode_guard = self.mode_lock.lock().await;
                    let PermissionModeChange {
                        prev_mode,
                        is_downgrade,
                        mode_rev,
                        auto_decisions,
                        agent_mode_sync,
                        immediate_restart_reason,
                    } = {
                                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.begin_permission_mode_change(&self.agent_id, parsed, |kind, tool_call| {
                            self.is_auto_edit_safe(kind, tool_call)
                        })
                    };
                    self.dispatch_changed.notify_one();
                    for (tx, dec) in auto_decisions {
                        let _ = tx.send(dec);
                    }
                    let _ = self.persist_to_disk();
                    if let Some(reason) = immediate_restart_reason {
                        self.emit_event(json!({
                            "type": "permission_mode_restart_required",
                            "target_mode": parsed.as_str(),
                            "reason": reason,
                        }));
                        return;
                    }
                    // Best-effort sync to agent's own mode if it advertises a matching one.
                    // If the agent refuses live mode switching during a running turn or on
                    // downgrade, fail closed and surface `permission_mode_restart_required`.
                    if let Some((acp_sid, child_gen, Some((cfg_id_opt, mode_id)), was_busy)) =
                        agent_mode_sync
                    {
                        let res = if let Some(cfg_id) = cfg_id_opt {
                            self.send_rpc_request_checked(
                                "session/set_config_option",
                                json!({
                                    "sessionId": acp_sid,
                                    "configId": cfg_id,
                                    "value": mode_id,
                                }),
                                Some(Duration::from_secs(6)),
                                child_gen,
                                move |st| {
                                    if st.perm_mode_rev != mode_rev {
                                        return Err("superseded permission mode change".into());
                                    }
                                    Ok(())
                                },
                            )
                            .await
                        } else {
                            self.send_rpc_request_checked(
                                "session/set_mode",
                                json!({
                                    "sessionId": acp_sid,
                                    "modeId": mode_id,
                                }),
                                Some(Duration::from_secs(6)),
                                child_gen,
                                move |st| {
                                    if st.perm_mode_rev != mode_rev {
                                        return Err("superseded permission mode change".into());
                                    }
                                    Ok(())
                                },
                            )
                            .await
                        };
                        match res {
                            Ok(_) => {
                                let applied = {
                                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                                    st.child_gen == child_gen
                                        && st.perm_mode_rev == mode_rev
                                        && st.finish_permission_sync(&self.agent_id, parsed)
                                };
                                let _ = self.persist_to_disk();
                                if applied {
                                    self.drain_next_queued_prompt();
                                }
                            }
                            Err(err) if was_busy || is_downgrade => {
                                let still_current = {
                                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                                    if st.child_gen == child_gen && st.perm_mode_rev == mode_rev {
                                        if is_downgrade {
                                            // Keep advertised mode at `prev_mode` and block prompts
                                            // until the user restarts or explicitly switches mode.
                                            st.permission_mode = prev_mode;
                                            st.mode_sync_pending = false;
                                            st.mode_downgrade_blocked = true;
                                            st.pending_downgrade_mode = Some(parsed);
                                            st.perm_mode_rev = st.perm_mode_rev.saturating_add(1);
                                            st.emit_permission_mode(prev_mode);
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if still_current {
                                    if is_downgrade {
                                        let _ = self.persist_to_disk();
                                    }
                                    self.emit_event(json!({
                                        "type": "permission_mode_restart_required",
                                        "target_mode": parsed.as_str(),
                                        "reason": err,
                                    }));
                                }
                            }
                            Err(err) => {
                                tracing::debug!(sid = %self.id, %err, "agent mode sync skipped");
                            }
                        }
                    }
                }
            }
            ViewerCommand::RestartAndContinue {
                mode,
                continue_prompt,
            } => {
                let Some(parsed) = AcpPermissionMode::parse(&mode) else {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": format!("Invalid permission mode '{mode}'; refusing restart."),
                    }));
                    return;
                };
                let session = self.clone();
                tokio::spawn(async move {
                    session
                        .restart_with_mode_and_continue(parsed, continue_prompt)
                        .await;
                });
            }
            ViewerCommand::RestartAdapter => {
                let session = self.clone();
                tokio::spawn(async move {
                    session.restart_adapter().await;
                });
            }
            ViewerCommand::HistoryPage {
                history_epoch,
                request_id,
                before_seq,
                limit,
            } => {
                self.read_history(
                    viewer_tx,
                    request_id,
                    history_epoch,
                    HistoryRead::Page { before_seq, limit },
                )
                .await;
            }
            ViewerCommand::HistoryDetail {
                history_epoch,
                request_id,
                seqs,
            } => {
                self.read_history(
                    viewer_tx,
                    request_id,
                    history_epoch,
                    HistoryRead::Detail { seqs },
                )
                .await;
            }
            ViewerCommand::Sync {
                after_seq,
                history_epoch,
                history_page_size,
                resume_history,
                sync_request_id,
            } => {
                self.subscribe_and_replay_with_epoch(
                    viewer_tx.clone(),
                    after_seq,
                    history_epoch.as_deref(),
                    history_page_size,
                    resume_history,
                    sync_request_id
                        .as_deref()
                        .filter(|id| !id.is_empty() && id.len() <= 128),
                );
                self.wake_if_needed();
                let need_quota = {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.provider_id.is_none() && st.latest_subscription_quota.is_none()
                };
                if need_quota {
                    self.spawn_refresh_subscription_quota(false);
                }
            }
            ViewerCommand::ListSubagents { session_id, child_id, request_id } => {
                let rows = self.list_subagents(&session_id, child_id).await;
                let reply = json!({"type":"subagents", "session_id":session_id,
                    "request_id":request_id, "rows":rows});
                let _ = viewer_tx.send(TerminalMessage {
                    msg_type: "output".into(),
                    session_id: self.id.clone(),
                    data: BASE64.encode(AcpWireEvent::new(0, reply).encode()),
                    ..Default::default()
                }).await;
            }
            ViewerCommand::StopBackgroundTask { session_id, task_id } => {
                let guard = |st: &SessionState| st.check_stop_task(&session_id, &task_id);
                let stop_target = {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard(&st).map(|_| (st.child_gen, st.claude_task_is_native_async(&task_id)))
                };
                let stopped = match stop_target {
                    Ok((generation, true)) if self.is_claude_agent() || self.agent_id == "codex" => {
                        self.send_rpc_request_checked(
                            "_session/async_task/stop",
                            json!({"sessionId": session_id, "asyncTaskId": task_id}),
                            Some(Duration::from_secs(10)),
                            generation,
                            guard,
                        )
                        .await
                        .is_ok()
                    }
                    Ok((generation, false)) if self.is_claude_agent() => self
                        .send_rpc_request_checked(
                            "_omt/stop_task",
                            json!({"sessionId": session_id, "taskId": task_id}),
                            Some(Duration::from_secs(10)),
                            generation,
                            guard,
                        )
                        .await
                        .is_ok(),
                    _ => false,
                };
                let reply = json!({"type":"task_stop_result", "session_id":session_id,
                    "task_id":task_id, "ok":stopped});
                let _ = viewer_tx.send(TerminalMessage {
                    msg_type: "output".into(),
                    session_id: self.id.clone(),
                    data: BASE64.encode(AcpWireEvent::new(0, reply).encode()),
                    ..Default::default()
                }).await;
            }
            ViewerCommand::SideQuestion { request_id, session_id, question } => {
                let answer = self.side_question(&session_id, question.trim()).await;
                let event = match answer {
                    Ok(answer) => json!({"type":"side_answer","request_id":request_id,"answer":answer}),
                    Err(error) => json!({"type":"side_answer","request_id":request_id,"error":error}),
                };
                let _ = viewer_tx.send(TerminalMessage {
                    msg_type: "output".into(),
                    session_id: self.id.clone(),
                    data: BASE64.encode(AcpWireEvent::new(0, event).encode()),
                    ..Default::default()
                }).await;
            }
            ViewerCommand::ListSessions { cwd, cursor } => {
                self.handle_list_sessions(cwd.as_deref(), cursor.as_deref(), viewer_tx)
                    .await;
            }
            ViewerCommand::NewSession => {
                if self.try_preclaim_session_switch(false) {
                    self.new_agent_session().await;
                }
            }
            ViewerCommand::LoadSession {
                session_id,
                cwd,
                fork,
                title,
                silent,
            } => {
                if self.try_preclaim_provider_switch() {
                    self.load_external_session_with_options(session_id, cwd, fork, title, silent)
                        .await;
                }
            }
            ViewerCommand::SetCwd { cwd } => {
                if self.try_preclaim_provider_switch() {
                    self.change_cwd(cwd).await;
                }
            }
            ViewerCommand::SetGoal { goal, action } => {
                let goal_cmd = match action.as_deref().map(str::trim) {
                    Some("clear") | Some("cancel") => GoalCommand::Clear,
                    Some("pause") => GoalCommand::Pause,
                    Some("resume") => GoalCommand::Resume,
                    _ => {
                        let trimmed = goal.trim();
                        if trimmed.is_empty() {
                            GoalCommand::Clear
                        } else {
                            GoalCommand::Set(trimmed.to_string())
                        }
                    }
                };
                self.handle_set_goal(goal_cmd, None, None).await;
            }
            ViewerCommand::RenameSession { name } => {
                self.handle_rename_session(name).await;
            }
            ViewerCommand::SetKeepAlive { keep_alive } => {
                self.apply_keep_alive(keep_alive);
            }
            ViewerCommand::SetAutoRetryLimit { limit } => {
                self.apply_auto_retry_limit(limit);
            }
            ViewerCommand::RetryNow => {
                let pending = self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .auto_retry_pending;
                if pending {
                    self.auto_retry_now.notify_waiters();
                }
            }
            ViewerCommand::PromoteAllQueued => {
                self.promote_all_queued_prompts().await;
            }
            ViewerCommand::EditLastMessage {
                text,
                attachments,
                client_req_id,
                confirm_fork,
            } => {
                self.handle_edit_last_message(text, attachments, client_req_id, confirm_fork)
                    .await;
            }
            ViewerCommand::RefreshQuota { force } => {
                self.spawn_refresh_subscription_quota(force);
            }
            ViewerCommand::ConsumeBankedReset { reset_id } => {
                self.spawn_consume_banked_reset(reset_id);
            }
            ViewerCommand::SubTermOpen {
                cols,
                rows,
                cwd,
                restart,
                sender_id,
            } => {
                self.handle_sub_term_open(viewer_tx, cols, rows, cwd, restart, sender_id)
                    .await;
            }
            ViewerCommand::SubTermInput { data, data_b64 } => {
                self.handle_sub_term_input(data, data_b64);
            }
            ViewerCommand::SubTermResize {
                cols,
                rows,
                sender_id,
            } => {
                self.handle_sub_term_resize(cols, rows, sender_id);
            }
            ViewerCommand::SubTermClose { force } => {
                self.handle_sub_term_close(viewer_tx, force).await;
            }
        }
    }

    fn spawn_consume_banked_reset(self: &Arc<Self>, reset_id: Option<String>) {
        let session = self.clone();
        let agent_id = self.agent_id.clone();
        tokio::spawn(async move {
            let res = crate::acp_quota::consume_banked_reset(&agent_id, reset_id.as_deref()).await;
            let ev = json!({
                "type": "banked_reset_result",
                "agent_id": agent_id,
                "reset_id": reset_id,
                "ok": res.ok,
                "outcome": res.outcome,
                "message": res.message,
            });
            session.emit_event(ev);
            session.spawn_refresh_subscription_quota(true);
        });
    }

    pub(in crate::acp) async fn handle_acp_quota_status_update(
        self: &Arc<Self>,
        params: Value,
        my_gen: u64,
    ) {
        let agent_id = self.agent_id.clone();
        let Some(mut quota) =
            crate::acp_quota::parse_acp_quota_status(&params, &agent_id, None, now_ms())
        else {
            return;
        };
        let mut quota = match tokio::task::spawn_blocking(move || {
            crate::acp_quota::enrich_claude_acp_quota(&mut quota);
            quota
        })
        .await
        {
            Ok(q) => q,
            Err(_) => return,
        };
        crate::acp_quota::merge_cached_codex_banked_resets(&mut quota).await;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.child_gen != my_gen || st.provider_id.is_some() || st.deleted {
            return;
        }
        let ev = json!({
            "type": "subscription_quota",
            "quota": quota,
        });
        if st.latest_subscription_quota.as_ref() != Some(&ev) {
            st.latest_subscription_quota = Some(ev.clone());
            st.emit_event(ev);
        }
    }

    pub(crate) fn spawn_refresh_subscription_quota(self: &Arc<Self>, force: bool) {
        let Some(spec) = omt_common::acp_agents::BuiltinAcpAgent::from_id(&self.agent_id)
            .map(omt_common::acp_agents::BuiltinAcpAgent::spec)
        else {
            return;
        };
        if spec.quota_probe == omt_common::acp_agents::AcpQuotaProbe::None {
            return;
        }
        let (session_cwd, live_quota_rpc) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.provider_id.is_some() {
                return;
            }
            let rpc = (st.supports_quota_status && st.running && !st.sleeping && st.acp_session_id.is_some())
                .then_some(st.child_gen);
            (st.cwd.clone(), rpc)
        };
        let session = self.clone();
        let agent_id = self.agent_id.clone();
        tokio::spawn(async move {
            let mut quota_opt = None;
            if let Some(child_gen) = live_quota_rpc
                && let Ok(reply) = session
                    .send_rpc_request_checked(
                        "quota/status",
                        json!({}),
                        Some(Duration::from_secs(8)),
                        child_gen,
                        |_| Ok(()),
                    )
                    .await
                && let Some(mut quota) =
                    crate::acp_quota::parse_acp_quota_status(&reply, &agent_id, None, now_ms())
            {
                if let Ok(mut enriched) = tokio::task::spawn_blocking(move || {
                    crate::acp_quota::enrich_claude_acp_quota(&mut quota);
                    quota
                })
                .await
                {
                    if agent_id.eq_ignore_ascii_case("codex") {
                        crate::acp_quota::merge_cached_codex_banked_resets(&mut enriched).await;
                        if force || enriched.banked_resets.is_empty() {
                            if let Some(aux) = crate::acp_quota::fetch_subscription_quota(
                                &agent_id,
                                None,
                                Some(session_cwd.as_str()),
                                force,
                            )
                            .await
                            {
                                if enriched.plan.is_none() {
                                    enriched.plan = aux.plan;
                                }
                                if !aux.banked_resets.is_empty() {
                                    enriched.banked_resets = aux.banked_resets;
                                }
                            }
                        }
                    }
                    quota_opt = Some(enriched);
                }
            }
            if quota_opt.is_none() {
                let agent_cmd = crate::acp_registry::resolve_agent(&agent_id)
                    .ok()
                    .map(|desc| desc.command);
                quota_opt = crate::acp_quota::fetch_subscription_quota(
                    &agent_id,
                    agent_cmd.as_deref(),
                    Some(session_cwd.as_str()),
                    force,
                )
                .await;
            }
            let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.provider_id.is_some() || st.deleted {
                return;
            }
            let Some(quota) = quota_opt else {
                if force {
                    st.emit_event(json!({
                        "type": "subscription_quota_refresh_done",
                        "agent_id": agent_id,
                    }));
                }
                return;
            };
            let ev = json!({
                "type": "subscription_quota",
                "quota": quota,
            });
            if force || st.latest_subscription_quota.as_ref() != Some(&ev) {
                st.latest_subscription_quota = Some(ev.clone());
                st.emit_event(ev);
            }
        });
    }
}
