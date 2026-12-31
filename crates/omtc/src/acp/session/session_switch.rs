use super::*;

impl AcpSession {
    pub(in crate::acp) async fn query_session_list(
        &self,
        cwd: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<AcpSessionListPage, String> {
        let (child_gen, supports_load, supports_list, supports_fork) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running || st.sleeping || st.resuming {
                return Err("agent process is not currently running".into());
            }
            (
                st.child_gen,
                st.supports_load_session,
                st.supports_list_sessions,
                st.supports_fork_session,
            )
        };
        if !supports_list {
            return Ok(AcpSessionListPage {
                agent_id: self.agent_id.clone(),
                sessions: Vec::new(),
                next_cursor: None,
                supports_list: false,
                supports_load,
                supports_fork,
            });
        }
        let mut params = serde_json::Map::new();
        if let Some(c) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
            params.insert("cwd".into(), Value::String(c.to_string()));
        }
        if let Some(cur) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
            params.insert("cursor".into(), Value::String(cur.to_string()));
        }
        let reply = self
            .send_rpc_request_checked(
                "session/list",
                Value::Object(params),
                Some(Duration::from_secs(35)),
                child_gen,
                |_| Ok(()),
            )
            .await?;
        let page = parse_acp_session_list_result(
            &self.agent_id,
            &reply,
            supports_list,
            supports_load,
            supports_fork,
        );
        Ok(finalize_session_list_page(page).await)
    }

    pub(in crate::acp) async fn handle_list_sessions(
        &self,
        cwd: Option<&str>,
        cursor: Option<&str>,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
    ) {
        let is_live = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.running && !st.sleeping && !st.resuming && st.acp_session_id.is_some()
        };
        let result = if is_live {
            match self.query_session_list(cwd, cursor).await {
                Ok(page) => Ok(page),
                Err(err) if is_rpc_timeout_err(&err) => Err(err),
                Err(_) => list_agent_sessions_ephemeral(&self.agent_id, cwd, cursor).await,
            }
        } else {
            list_agent_sessions_ephemeral(&self.agent_id, cwd, cursor).await
        };
        let ev = match result {
            Ok(page) => {
                session_list_cache_put(
                    session_list_cache_key(&self.agent_id, cwd, cursor),
                    page.clone(),
                );
                json!({
                    "type": "session_list_result",
                    "agent_id": page.agent_id,
                    "sessions": page.sessions,
                    "next_cursor": page.next_cursor,
                    "supports_list": page.supports_list,
                    "supports_load": page.supports_load,
                    "supports_fork": page.supports_fork,
                })
            }
            Err(err) => json!({
                "type": "session_list_result",
                "agent_id": self.agent_id,
                "sessions": [],
                "error": err,
            }),
        };
        let wire = AcpWireEvent::new(0, ev);
        let msg = TerminalMessage {
            msg_type: "output".into(),
            session_id: self.id.clone(),
            data: BASE64.encode(wire.encode()),
            ..Default::default()
        };
        let _ = viewer_tx.send(msg).await;
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn load_external_session(
        self: &Arc<Self>,
        raw_session_id: String,
        raw_cwd: Option<String>,
        do_fork: bool,
        raw_title: Option<String>,
    ) {
        self.load_external_session_with_options(raw_session_id, raw_cwd, do_fork, raw_title, false)
            .await;
    }

    pub(crate) async fn load_external_session_with_options(
        self: &Arc<Self>,
        raw_session_id: String,
        raw_cwd: Option<String>,
        do_fork: bool,
        raw_title: Option<String>,
        silent: bool,
    ) {
        struct SwitchGuard {
            state: Arc<StdMutex<SessionState>>,
        }
        impl Drop for SwitchGuard {
            fn drop(&mut self) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.clear_replay_on_abort();
            }
        }
        let _guard = SwitchGuard {
            state: self.state.clone(),
        };

        let target_sid = raw_session_id.trim().to_string();
        if target_sid.is_empty() || target_sid.len() > 256 {
            if !silent {
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": "Invalid historical session ID.",
                }));
            }
            return;
        }

        let _mode_guard = self.mode_lock.lock().await;
        let _resume_guard = self.resume_lock.lock().await;

        let (
            cur_cwd,
            sleeping,
            was_exited,
            prev_exit_code,
            prev_explicit_kill,
            child_gen,
            supports_load,
            supports_fork,
            prev_acp_sid_live,
            has_own_history,
        ) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.deleted {
                if !silent {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": "Agent session has been deleted.",
                    }));
                }
                return;
            }
            if do_fork && (!st.supports_fork_session || st.has_active_background_tasks()) {
                let message = if st.supports_fork_session {
                    "Wait for background tasks to finish before switching to a branch."
                } else {
                    "This agent does not advertise ACP session/fork support."
                };
                drop(st);
                if !silent {
                    self.emit_event(json!({"type": "turn_error", "message": message}));
                }
                return;
            }
            if st.turn_active || !st.queued_prompts.is_empty() {
                if !silent {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": "Wait for the current turn to finish (or cancel it) before loading a historical session.",
                    }));
                }
                return;
            }
            (
                st.current_cwd(),
                st.sleeping,
                !st.running,
                st.exit_code,
                st.explicit_kill,
                st.child_gen,
                st.supports_load_session,
                st.supports_fork_session,
                st.acp_session_id.clone(),
                st.next_seq > 1,
            )
        };

        let in_place_self_fork = do_fork
            && has_own_history
            && prev_acp_sid_live.as_deref() == Some(target_sid.as_str());
        let external_fork_parent = if do_fork && !in_place_self_fork {
            self.store_dir
                .as_deref()
                .and_then(|dir| find_fork_parent_on_disk(dir, &self.id, &self.agent_id, &target_sid))
        } else {
            None
        };
        let skip_post_fork_replay = in_place_self_fork || external_fork_parent.is_some();

        let target_cwd_raw = raw_cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cur_cwd);
        let resolved_cwd = match resolve_cwd(target_cwd_raw) {
            Ok(p) => p,
            Err(err) => {
                if !silent {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": format!("Cannot load session: {err}"),
                    }));
                }
                return;
            }
        };
        let target_cwd = crate::device_paths::display_directory(&resolved_cwd);
        let cwd_changed = target_cwd != cur_cwd;

        if !cwd_changed && !sleeping && !was_exited {
            if !do_fork && !supports_load {
                if !silent {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": "This agent does not advertise ACP loadSession support.",
                    }));
                }
                return;
            }
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.reset_child_settings();
            }
            match self
                .open_external_session_rpc(ExternalSessionOpenSpec {
                    target_sid: target_sid.clone(),
                    cwd: &target_cwd,
                    do_fork,
                    supports_load,
                    supports_fork,
                    expected_gen: child_gen,
                    timeout: Duration::from_secs(45),
                    buffered_replay: true,
                    claude_meta: self.build_claude_session_meta_from_state(),
                    emit_startup_steps: false,
                    skip_post_fork_replay,
                })
                .await
            {
                Ok((resolved_sid, meta, replayed_events)) => {
                    if let Err(err) = self
                        .sync_opened_session_settings(&resolved_sid, child_gen, &meta, true)
                        .await
                    {
                        if !silent {
                            self.emit_event(json!({
                                "type": "turn_error",
                                "message": format!("Loaded session failed permission/model verification: {err}"),
                            }));
                        }
                        return;
                    }
                    if let Some(ref old_sid) = prev_acp_sid_live
                        && old_sid != &resolved_sid
                    {
                        self.close_acp_session_best_effort(old_sid, child_gen).await;
                    }
                    let preserve_history = in_place_self_fork
                        || (replayed_events.is_empty()
                            && prev_acp_sid_live.as_deref() == Some(target_sid.as_str()));
                    let synced_name = resolve_loaded_session_title(
                        &self.agent_id,
                        &meta,
                        raw_title.as_deref(),
                        &resolved_sid,
                        &target_sid,
                    );
                    self.commit_loaded_session_state(
                        resolved_sid,
                        target_cwd,
                        None,
                        meta,
                        replayed_events,
                        do_fork,
                        preserve_history,
                        external_fork_parent,
                        silent,
                        synced_name,
                    );
                }
                Err(err) => {
                    if silent {
                        tracing::debug!(sid = %self.id, %err, "silent Agent history backfill failed");
                    } else {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "message": format!("Failed to {} historical session: {err}", if do_fork { "fork" } else { "load" }),
                        }));
                    }
                }
            }
            return;
        }

        let prev_cwd = cur_cwd.clone();
        let prev_acp_sid = prev_acp_sid_live;
        let old_lease = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.begin_respawn_child()
        };
        if was_exited && !silent {
            self.emit_event(json!({
                "type": "agent_status",
                "state": "resuming",
            }));
        }
        self.terminate_child_process(None).await;
        if let Some((proxy, tok)) = old_lease {
            proxy.revoke_token(&tok);
        }

        match self
            .respawn_child_and_open(
                resolved_cwd,
                RespawnOpenMode::ExternalSession {
                    session_id: target_sid.clone(),
                    fork: do_fork,
                    skip_post_fork_replay,
                },
            )
            .await
        {
            Ok((resolved_sid, meta, replayed_events, ready_override)) => {
                let preserve_history = in_place_self_fork
                    || (replayed_events.is_empty()
                        && prev_acp_sid.as_deref() == Some(target_sid.as_str()));
                let synced_name = resolve_loaded_session_title(
                    &self.agent_id,
                    &meta,
                    raw_title.as_deref(),
                    &resolved_sid,
                    &target_sid,
                );
                self.commit_loaded_session_state(
                    resolved_sid,
                    target_cwd,
                    Some(ready_override),
                    meta,
                    replayed_events,
                    do_fork,
                    preserve_history,
                    external_fork_parent,
                    silent,
                    synced_name,
                );
            }
            Err(err) => {
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if was_exited {
                        st.rollback_to_exited(
                            prev_cwd,
                            prev_acp_sid,
                            prev_exit_code,
                            prev_explicit_kill,
                        );
                    } else {
                        st.rollback_to_sleeping(prev_cwd, prev_acp_sid);
                    }
                }
                if was_exited {
                    self.emit_event(json!({
                        "type": "agent_status",
                        "state": "exited",
                        "exit_code": prev_exit_code,
                    }));
                    self.notify_catalog();
                }
                if silent {
                    tracing::debug!(sid = %self.id, %err, "silent Agent history backfill failed after respawn");
                } else {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": format!("Failed to {} historical session: {err}", if do_fork { "fork" } else { "load" }),
                    }));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_loaded_session_state(
        &self,
        resolved_sid: String,
        target_cwd: String,
        ready_override: Option<Value>,
        meta: Value,
        replayed_events: Vec<Value>,
        was_fork: bool,
        preserve_history: bool,
        fork_parent: Option<(ForkParent, Vec<ForkAncestorSegment>)>,
        silent: bool,
        synced_name: Option<String>,
    ) {
        let new_epoch = generate_perm_epoch().unwrap_or_else(|_| format!("ep-{}", now_ms()));
        let claude_seed = if self.is_claude_agent() {
            read_claude_fork_edit_seed(&self.extra_env, &resolved_sid)
        } else {
            None
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.commit_loaded_session(LoadedSessionCommit {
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
            });
            if !supports_fork_edit_agent(&self.agent_id) {
                st.fork_edit_user_turns = 0;
                st.fork_edit_prev_point = None;
                st.fork_edit_last_completed_msg_id = None;
                st.fork_edit_current_turn_msg_id = None;
            } else if let Some((turns, prev_point, last_msg_id)) = claude_seed {
                st.fork_edit_user_turns = turns;
                st.fork_edit_prev_point = prev_point;
                st.fork_edit_last_completed_msg_id = last_msg_id;
                st.fork_edit_current_turn_msg_id = None;
            }
        }
        let _ = self.persist_to_disk();
        self.notify_catalog();
    }

    pub(crate) async fn new_agent_session(self: &Arc<Self>) {
        self.reopen_in_directory(None).await;
    }

    pub(crate) async fn change_cwd(self: &Arc<Self>, raw_cwd: String) {
        self.reopen_in_directory(Some(raw_cwd)).await;
    }

    // A fresh conversation gets a clean child even for adapters that keep
    // process-wide context. Only a directory change may reload the old ID.
    async fn reopen_in_directory(self: &Arc<Self>, directory: Option<String>) {
        struct SwitchGuard {
            state: Arc<StdMutex<SessionState>>,
        }
        impl Drop for SwitchGuard {
            fn drop(&mut self) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.provider_switching = false;
            }
        }
        let _guard = SwitchGuard {
            state: self.state.clone(),
        };

        let fresh = directory.is_none();
        let raw_cwd = directory.unwrap_or_else(|| {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).current_cwd()
        });
        let resolved_cwd = match resolve_cwd(&raw_cwd) {
            Ok(p) => p,
            Err(err) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": format!("Cannot switch working directory: {err}"),
                }));
                return;
            }
        };
        let target_cwd = crate::device_paths::display_directory(&resolved_cwd);

        let _mode_guard = self.mode_lock.lock().await;
        let _resume_guard = self.resume_lock.lock().await;

        let (cur_cwd, sleeping, prev_acp_sid) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running || st.deleted || st.turn_active || !st.queued_prompts.is_empty()
                || (fresh && (st.has_active_background_tasks() || st.auto_retry_pending
                    || !st.pending_permissions.is_empty() || st.resuming
                    || !matches!(st.agent_state.as_str(), "idle" | "sleeping")))
            {
                drop(st);
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": "Wait for the agent to be idle before switching sessions or directories.",
                }));
                return;
            }
            (st.current_cwd(), st.sleeping, st.acp_session_id.clone())
        };

        if !fresh && target_cwd == cur_cwd {
            self.emit_event(json!({
                "type": "system_notice",
                "text": format!("Already in working directory {target_cwd}."),
            }));
            return;
        }

        if !fresh && sleeping {
            #[cfg(unix)]
            let cwd_fd = match open_cwd_dir_fd(&resolved_cwd) {
                Ok(fd) => fd,
                Err(err) => {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": format!("Cannot open directory {target_cwd}: {err}"),
                    }));
                    return;
                }
            };
            *self.cwd_canonical.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(resolved_cwd.clone());
            #[cfg(unix)]
            {
                *self.cwd_dir_fd.lock().unwrap_or_else(|e| e.into_inner()) = Some(cwd_fd);
            }
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.commit_cwd_sleeping(target_cwd.clone());
            }
            let _ = self.persist_to_disk();
            self.notify_catalog();
            self.emit_event(json!({
                "type": "agent_status",
                "state": "sleeping",
                "agent_id": self.agent_id,
                "agent_name": self.agent_name,
                "cwd": target_cwd,
            }));
            self.emit_event(json!({
                "type": "system_notice",
                "text": format!("Working directory changed to {target_cwd}."),
                "prev_cwd": cur_cwd,
                "cwd": target_cwd,
            }));
            return;
        }

        let (old_lease, generation) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.begin_respawn_child(), st.child_gen)
        };
        if fresh {
            self.emit_event(json!({"type": "agent_status", "state": "resuming", "reason": "new_session"}));
        }
        self.terminate_child_process(Some(generation)).await;
        if let Some((proxy, tok)) = old_lease {
            proxy.revoke_token(&tok);
        }

        let mode = if fresh {
            RespawnOpenMode::Fresh
        } else {
            RespawnOpenMode::SwitchCwd { prev_session_id: prev_acp_sid.clone() }
        };
        match self.respawn_child_and_open(resolved_cwd, mode).await {
            Ok((new_sid, meta, _, ready_ev)) if fresh => {
                let new_epoch = generate_perm_epoch().unwrap_or_else(|_| format!("ep-{}", now_ms()));
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    // Repeated clicks on + must not replace the return target with an empty session.
                    let previous = st.previous_conversation.take().or_else(|| {
                        prev_acp_sid.filter(|_| !st.unprompted_local)
                            .map(|session_id| PreviousConversation { session_id, cwd: cur_cwd })
                    });
                    let pinned = st.omt_name_pinned;
                    st.commit_loaded_session(LoadedSessionCommit {
                        resolved_sid: new_sid,
                        target_cwd,
                        ready_override: Some(ready_ev),
                        meta,
                        replayed_events: Vec::new(),
                        was_fork: false,
                        preserve_history: false,
                        fork_parent: None,
                        silent: true,
                        new_epoch,
                        synced_name: None,
                    });
                    // session/new describes defaults before sync_opened_session_settings.
                    let model = st.child_settings.model.clone();
                    st.sync_current_model(model);
                    st.sync_current_mode(&self.agent_id);
                    st.previous_conversation = previous;
                    st.omt_name_pinned = pinned;
                    st.pending_agent_rename = None;
                    st.unprompted_local = matches!(self.agent_id.as_str(), "claude" | "codex" | "pi" | "qoder");
                }
                let _ = self.persist_to_disk();
                self.notify_catalog();
            }
            Ok((new_sid, _meta, _replayed, ready_ev)) => {
                let preserved = prev_acp_sid.as_deref() == Some(new_sid.as_str());
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.commit_cwd_live(target_cwd.clone(), new_sid.clone(), ready_ev.clone());
                }
                let _ = self.persist_to_disk();
                self.notify_catalog();
                self.emit_event(ready_ev);
                self.emit_event(json!({
                    "type": "agent_status",
                    "state": "idle",
                    "agent_id": self.agent_id,
                    "agent_name": self.agent_name,
                    "cwd": target_cwd,
                }));
                self.emit_event(json!({
                    "type": "system_notice",
                    "text": if preserved {
                        format!("Working directory changed to {target_cwd} (conversation context preserved).")
                    } else {
                        format!("Working directory changed to {target_cwd} (started fresh agent context for the new directory).")
                    },
                    "prev_cwd": cur_cwd,
                    "cwd": target_cwd,
                }));
            }
            Err(err) => {
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.rollback_to_sleeping(cur_cwd, prev_acp_sid);
                }
                if fresh {
                    self.emit_event(json!({"type": "agent_status", "state": "sleeping"}));
                    self.notify_catalog();
                }
                let action = if fresh { "start a new agent session" } else { "switch working directory" };
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": format!("Failed to {action}: {err}"),
                }));
            }
        }
    }
}
