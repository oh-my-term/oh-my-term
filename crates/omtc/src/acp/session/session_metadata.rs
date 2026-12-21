use super::*;

impl AcpSession {
    /// Propagate a user-edited initial session name to the ACP agent right after
    /// initialization succeeds, while keeping `omt_name_pinned = true` so the
    /// agent's turn-1 auto-title generator cannot overwrite the user's explicit name.
    pub(crate) async fn apply_initial_user_session_name(self: &Arc<Self>, raw_name: String) {
        let clean = raw_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if clean.is_empty() {
            return;
        }
        let builtin = omt_common::acp_agents::BuiltinAcpAgent::from_id(&self.agent_id);
        let rename_protocol = builtin
            .map(|agent| agent.spec().rename_protocol)
            .unwrap_or(omt_common::acp_agents::AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName);

        let agent_target = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.synced_session_name = Some(clean.clone());
            st.omt_name_pinned = true;
            if let Some(Value::Object(ref mut map)) = st.ready_event {
                map.insert("session_name".into(), Value::String(clean.clone()));
            }
            if !st.running || st.sleeping || st.resuming {
                st.pending_agent_rename = Some(clean.clone());
                None
            } else if let Some(acp_sid) = st.acp_session_id.clone() {
                st.last_agent_synced_name = Some(clean.clone());
                st.pending_agent_rename = None;
                Some((acp_sid, st.child_gen))
            } else {
                st.pending_agent_rename = Some(clean.clone());
                None
            }
        };

        let _ = self.persist_to_disk();
        let Some((acp_sid, child_gen)) = agent_target else {
            return;
        };

        let is_method_not_found = |err: &str| {
            err.contains("-32601") || err.to_ascii_lowercase().contains("method not found")
        };
        let title_params = json!({
            "sessionId": acp_sid,
            "title": clean,
        });
        match self
            .send_rpc_request_checked(
                "session/set_title",
                title_params.clone(),
                Some(RPC_TIMEOUT),
                child_gen,
                |_| Ok(()),
            )
            .await
        {
            Ok(_) => return,
            Err(err) if is_method_not_found(&err) => {}
            Err(err) => {
                tracing::debug!(sid = %self.id, agent = %self.agent_id, %err, "initial ACP session/set_title failed");
                return;
            }
        }

        if rename_protocol == omt_common::acp_agents::AcpRenameProtocol::CodexRpcWithSlashFallback {
            match self
                .send_rpc_request_checked(
                    "_session/rename",
                    title_params,
                    Some(RPC_TIMEOUT),
                    child_gen,
                    |_| Ok(()),
                )
                .await
            {
                Ok(_) => return,
                Err(err) if is_method_not_found(&err) => {}
                Err(err) => {
                    tracing::debug!(sid = %self.id, agent = %self.agent_id, %err, "initial ACP _session/rename failed");
                    return;
                }
            }
        }

        if builtin == Some(omt_common::acp_agents::BuiltinAcpAgent::Claude) {
            let sid_for_disk = acp_sid.clone();
            let title_for_disk = clean.clone();
            let wrote = tokio::task::spawn_blocking(move || {
                persist_claude_custom_title(&sid_for_disk, &title_for_disk)
            })
            .await
            .unwrap_or(false);
            if !wrote {
                // Brand-new Claude sessions create their JSONL transcript on
                // disk on the first turn; defer persisting custom-title until
                // after turn 1 completes.
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.pending_claude_custom_title = Some(clean);
            }
        }
    }

    pub(crate) async fn handle_rename_session(self: &Arc<Self>, raw_name: String) {
        let clean = raw_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if clean.is_empty() {
            return;
        }

        let builtin = omt_common::acp_agents::BuiltinAcpAgent::from_id(&self.agent_id);
        let rename_protocol = builtin
            .map(|agent| agent.spec().rename_protocol)
            .unwrap_or(omt_common::acp_agents::AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName);

        // Always update & persist OMT's own session name first so omta keeps
        // the user's title even when the underlying agent is sleeping, exited,
        // or does not support agent-side rename.
        let mut persist_and_notify = false;
        let agent_target = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.synced_session_name.as_deref() != Some(clean.as_str()) {
                st.synced_session_name = Some(clean.clone());
                st.synced_session_name_rev = st.synced_session_name_rev.saturating_add(1);
                if let Some(Value::Object(ref mut map)) = st.ready_event {
                    map.insert("session_name".into(), Value::String(clean.clone()));
                }
                persist_and_notify = true;
            }
            if !st.running {
                st.omt_name_pinned = true;
                None
            } else if st.last_agent_synced_name.as_deref() == Some(clean.as_str()) {
                None
            } else if st.sleeping || st.resuming || st.acp_session_id.is_none() {
                st.pending_agent_rename = Some(clean.clone());
                st.omt_name_pinned = true;
                None
            } else if let Some(acp_sid) = st.acp_session_id.clone() {
                st.last_agent_synced_name = Some(clean.clone());
                st.pending_agent_rename = None;
                Some((
                    acp_sid,
                    st.child_gen,
                    st.turn_active,
                    st.has_command("rename"),
                    st.has_command("name"),
                ))
            } else {
                st.pending_agent_rename = Some(clean.clone());
                st.omt_name_pinned = true;
                None
            }
        };

        if persist_and_notify {
            self.emit_event(json!({
                "type": "session_name_update",
                "name": clean,
            }));
            self.notify_catalog();
            let _ = self.persist_to_disk();
        }

        let Some((acp_sid, child_gen, turn_active, has_rename_cmd, has_name_cmd)) = agent_target
        else {
            return;
        };

        let is_method_not_found = |err: &str| {
            err.contains("-32601") || err.to_ascii_lowercase().contains("method not found")
        };

        let mark_omt_name_pinned = |pinned: bool| {
            let changed = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.omt_name_pinned != pinned {
                    st.omt_name_pinned = pinned;
                    true
                } else {
                    false
                }
            };
            if changed {
                let _ = self.persist_to_disk();
            }
        };

        let title_params = json!({
            "sessionId": acp_sid,
            "title": clean,
        });
        match self
            .send_rpc_request_checked(
                "session/set_title",
                title_params.clone(),
                Some(RPC_TIMEOUT),
                child_gen,
                |_| Ok(()),
            )
            .await
        {
            Ok(_) => {
                mark_omt_name_pinned(false);
                return;
            }
            Err(err) if is_method_not_found(&err) => {}
            Err(err) => {
                tracing::debug!(sid = %self.id, agent = %self.agent_id, %err, "ACP session/set_title failed");
                mark_omt_name_pinned(true);
                return;
            }
        }

        if rename_protocol == omt_common::acp_agents::AcpRenameProtocol::CodexRpcWithSlashFallback {
            match self
                .send_rpc_request_checked(
                    "_session/rename",
                    title_params,
                    Some(RPC_TIMEOUT),
                    child_gen,
                    |_| Ok(()),
                )
                .await
            {
                Ok(_) => {
                    mark_omt_name_pinned(false);
                    return;
                }
                Err(err) if is_method_not_found(&err) => {}
                Err(err) => {
                    tracing::debug!(sid = %self.id, agent = %self.agent_id, %err, "ACP _session/rename failed");
                    mark_omt_name_pinned(true);
                    return;
                }
            }
        }

        let slash_cmd = match rename_protocol {
            omt_common::acp_agents::AcpRenameProtocol::CodexRpcWithSlashFallback
            | omt_common::acp_agents::AcpRenameProtocol::RpcWithSlashRename => {
                if has_rename_cmd {
                    Some(format!("/rename {clean}"))
                } else {
                    None
                }
            }
            omt_common::acp_agents::AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName => {
                if has_rename_cmd {
                    Some(format!("/rename {clean}"))
                } else if has_name_cmd {
                    Some(format!("/name {clean}"))
                } else {
                    None
                }
            }
        };

        if let Some(cmd_text) = slash_cmd {
            mark_omt_name_pinned(false);
            self.submit_prompt(cmd_text, Vec::new(), turn_active.then_some("queue"), None)
                .await;
            return;
        }

        // Claude Code ACP (@zed-industries/claude-code-acp) lacks session/set_title
        // and does not expose TUI `/rename` in headless SDK mode; persist Claude's
        // native `custom-title` entry directly so both `claude --resume` and OMT's
        // session list see the renamed title without polluting conversation turns.
        if builtin == Some(omt_common::acp_agents::BuiltinAcpAgent::Claude) {
            let sid_for_disk = acp_sid.clone();
            let title_for_disk = clean.clone();
            let wrote = tokio::task::spawn_blocking(move || {
                persist_claude_custom_title(&sid_for_disk, &title_for_disk)
            })
            .await
            .unwrap_or(false);
            if wrote {
                tracing::debug!(
                    sid = %self.id,
                    acp_sid = %acp_sid,
                    "persisted Claude native custom-title on disk"
                );
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.pending_claude_custom_title = None;
            } else {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.pending_claude_custom_title = Some(clean.clone());
            }
            // Pin OMT session name so claude-code-acp cannot revert it with a
            // stale first-user-message title.
            mark_omt_name_pinned(true);
            return;
        }

        mark_omt_name_pinned(true);
        tracing::debug!(
            sid = %self.id,
            agent = %self.agent_id,
            "preserving OMT session name locally: agent has no supported rename RPC or advertised /rename|/name command"
        );
    }

    pub(in crate::acp) async fn handle_set_goal(
        self: &Arc<Self>,
        cmd: GoalCommand,
        delivery: Option<&str>,
        client_req_id: Option<String>,
    ) {
        let goal_protocol = omt_common::acp_agents::BuiltinAcpAgent::from_id(&self.agent_id)
            .map(|agent| agent.spec().goal_protocol)
            .unwrap_or(omt_common::acp_agents::AcpGoalProtocol::SlashSetOnly);
        let has_native_goal_cmd = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                let cur_goal = st.active_goal.clone();
                drop(st);
                self.emit_event(json!({ "type": "goal_update", "goal": cur_goal }));
                self.emit_event(json!({
                    "type": "turn_error",
                    "client_req_id": client_req_id,
                    "message": "Agent session has exited.",
                }));
                return;
            }
            st.has_command("goal")
        };

        if goal_protocol == omt_common::acp_agents::AcpGoalProtocol::CodexRpcWithSlashFallback {
            let awake = {
                let _mode_guard = self.mode_lock.lock().await;
                let _resume_guard = self.resume_lock.lock().await;
                self.ensure_awake_locked(&_mode_guard, &_resume_guard, None, None)
                    .await
            };
            let (acp_sid, child_gen) = match awake {
                Ok(pair) => pair,
                Err(err) => {
                    let cur_goal = self.state.lock().unwrap_or_else(|e| e.into_inner()).active_goal.clone();
                    self.emit_event(json!({ "type": "goal_update", "goal": cur_goal }));
                    self.emit_event(json!({
                        "type": "turn_error",
                        "client_req_id": client_req_id,
                        "message": format!("Failed to wake Codex session for goal update: {err}"),
                    }));
                    return;
                }
            };
            let mut params = json!({
                "sessionId": acp_sid,
                "action": cmd.action_str(),
            });
            if let GoalCommand::Set(ref objective) = cmd {
                params["objective"] = Value::String(objective.clone());
            }
            match self
                .send_rpc_request_checked("_session/goal", params, Some(RPC_TIMEOUT), child_gen, |_| Ok(()))
                .await
            {
                Ok(_) => {
                    self.apply_local_goal_state(&cmd, Some("codex_rpc"));
                    return;
                }
                Err(err) if err.contains("-32601") || err.to_ascii_lowercase().contains("method not found") => {
                    // Fall through to standard `/goal` slash prompt when adapter lacks `_session/goal`.
                }
                Err(err) => {
                    let cur_goal = self.state.lock().unwrap_or_else(|e| e.into_inner()).active_goal.clone();
                    self.emit_event(json!({ "type": "goal_update", "goal": cur_goal }));
                    self.emit_event(json!({
                        "type": "turn_error",
                        "client_req_id": client_req_id,
                        "message": format!("Failed to update Codex goal: {err}"),
                    }));
                    return;
                }
            }
        }

        let prompt_text = match &cmd {
            GoalCommand::Set(objective) => Some(format!("/goal {objective}")),
            GoalCommand::Clear => match goal_protocol {
                omt_common::acp_agents::AcpGoalProtocol::AntigravitySlashCancel => {
                    Some("/goal cancel".to_string())
                }
                omt_common::acp_agents::AcpGoalProtocol::SlashClearPauseResume => {
                    Some("/goal clear".to_string())
                }
                omt_common::acp_agents::AcpGoalProtocol::CodexRpcWithSlashFallback
                | omt_common::acp_agents::AcpGoalProtocol::SlashSetOnly => {
                    has_native_goal_cmd.then(|| "/goal clear".to_string())
                }
            },
            GoalCommand::Pause => match goal_protocol {
                omt_common::acp_agents::AcpGoalProtocol::SlashClearPauseResume => {
                    Some("/goal pause".to_string())
                }
                omt_common::acp_agents::AcpGoalProtocol::AntigravitySlashCancel
                | omt_common::acp_agents::AcpGoalProtocol::CodexRpcWithSlashFallback
                | omt_common::acp_agents::AcpGoalProtocol::SlashSetOnly => {
                    has_native_goal_cmd.then(|| "/goal pause".to_string())
                }
            },
            GoalCommand::Resume => match goal_protocol {
                omt_common::acp_agents::AcpGoalProtocol::SlashClearPauseResume => {
                    Some("/goal resume".to_string())
                }
                omt_common::acp_agents::AcpGoalProtocol::AntigravitySlashCancel
                | omt_common::acp_agents::AcpGoalProtocol::CodexRpcWithSlashFallback
                | omt_common::acp_agents::AcpGoalProtocol::SlashSetOnly => {
                    has_native_goal_cmd.then(|| "/goal resume".to_string())
                }
            },
        };

        self.apply_local_goal_state(&cmd, Some("slash_command"));
        if let Some(text) = prompt_text {
            self.submit_prompt(text, Vec::new(), delivery, client_req_id)
                .await;
        }
    }

    fn apply_local_goal_state(&self, cmd: &GoalCommand, source: Option<&str>) {
        let now = now_ms();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let next = match cmd {
                GoalCommand::Set(objective) => Some(AcpGoalState {
                    objective: truncate_str(objective.trim(), 4096),
                    status: "active".to_string(),
                    source: source.map(String::from),
                    updated_at_ms: now,
                }),
                GoalCommand::Clear => None,
                GoalCommand::Pause => st.active_goal.clone().map(|mut g| {
                    g.status = "paused".to_string();
                    g.updated_at_ms = now;
                    g
                }),
                GoalCommand::Resume => st.active_goal.clone().map(|mut g| {
                    g.status = "active".to_string();
                    g.updated_at_ms = now;
                    g
                }),
            };
            st.set_active_goal(next);
        }
        let _ = self.persist_to_disk();
    }
}
