use super::*;

impl AcpSession {
    pub(in crate::acp) async fn respawn_child_and_open(
        self: &Arc<Self>,
        resolved_cwd: PathBuf,
        mode: RespawnOpenMode,
    ) -> Result<(String, Value, Vec<Value>, Value), String> {
        let target_cwd = crate::device_paths::display_directory(&resolved_cwd);
        let loaded_existing = matches!(mode, RespawnOpenMode::ExternalSession { .. });
        let resolved_agent = {
            #[cfg(test)]
            {
                // Keep the injected adapter even when the real agent is on PATH.
                self.test_descriptor
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .map_or_else(|| resolve_agent(&self.agent_id), Ok)
            }
            #[cfg(not(test))]
            {
                resolve_agent(&self.agent_id)
            }
        };
        let descriptor = resolved_agent?;
        #[cfg(unix)]
        let cwd_fd = open_cwd_dir_fd(&resolved_cwd)?;

        let (state_provider_id, state_selected_model) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.provider_id.clone(), st.selected_model_id.clone())
        };
        let mut command = agent_command(
            &descriptor,
            &self.extra_env,
            &resolved_cwd,
            state_provider_id.is_some(),
        )?;
        let mut new_lease: Option<(Arc<crate::llm_proxy::LlmProxy>, String)> = None;
        let mut new_proxy_env: Option<HashMap<String, String>> = None;
        let mut routed_model = None;
        if let Some(ref pid) = state_provider_id {
            let provider = crate::llm_proxy::resolve_provider_for_agent(pid, &self.agent_id)?;
            let proxy = crate::llm_proxy::LlmProxy::global().await?;
            let AgentProxyBinding {
                token: tok,
                env: mut proxy_env,
                args: proxy_args,
                routed_model: route,
            } = proxy.bind_session_lease_for_agent(
                &self.id,
                &self.agent_id,
                provider,
                state_selected_model.as_deref(),
                command.as_std(),
            )?;
            if let Err(error) = crate::acp_registry::configure_codex_proxy_launcher(
                &descriptor.command,
                &[&self.extra_env, &descriptor.env],
                &mut proxy_env,
            ) {
                proxy.revoke_token(&tok);
                return Err(error);
            }
            crate::llm_proxy::strip_proxy_env(command.as_std_mut());
            routed_model = route;
            command.envs(&proxy_env).args(proxy_args);
            new_proxy_env = Some(proxy_env);
            new_lease = Some((proxy, tok));
        }

        let init_timeout = init_timeout_for_command(&descriptor.command);
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                if let Some((proxy, tok)) = new_lease.take() {
                    proxy.revoke_token(&tok);
                }
                return Err(format!("failed to relaunch ACP agent: {err}"));
            }
        };
        let pid = child.id().unwrap_or(0);
        let child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ACP child stdin unavailable".to_string())?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ACP child stdout unavailable".to_string())?;
        let child_stderr = child.stderr.take();

        let my_gen = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.child_gen = st.child_gen.saturating_add(1);
            st.pid = pid;
            st.last_stderr_category = None;
            st.child_gen
        };
        {
            *self.stdin.lock().await = Some(child_stdin);
            *self.child.lock().await = Some(child);
        }

        let stderr_task = self.monitor_stderr(child_stderr, my_gen);
        let reader_session = self.clone();
        tokio::spawn(async move {
            reader_session.run_stdout_loop(child_stdout, my_gen, routed_model).await;
        });

        let open_timeout = session_open_timeout(&self.agent_id, init_timeout, configured_init_timeout());
        let init_val = match self
            .send_rpc_request_checked(
                "initialize",
                self.initialize_params(),
                Some(init_timeout),
                my_gen,
                |_| Ok(()),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                let err = startup_issue(stderr_task).await.map_or(err, |issue| issue.message);
                if let Some((proxy, tok)) = new_lease.take() {
                    proxy.revoke_token(&tok);
                }
                self.terminate_child_process(None).await;
                return Err(format!("ACP initialize failed: {err}"));
            }
        };

        let init_caps = init_val
            .get("agentCapabilities")
            .or_else(|| init_val.get("agent_capabilities"));
        let (supports_load, supports_list, supports_fork) = parse_session_capabilities(init_caps);
        let supports_quota = parse_quota_capability(init_caps);
        let supports_native_subagents = parse_native_subagents_capability(&init_val, init_caps);
        let prompt_caps = parse_prompt_capabilities(&init_val, init_caps);
        let agent_info = init_val
            .get("agentInfo")
            .or_else(|| init_val.get("agent_info"));
        let agent_version = agent_info
            .and_then(|i| i.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let reported_name = agent_info
            .and_then(|i| i.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&self.agent_name)
            .to_string();
        let legacy_adapter = detect_legacy_claude_adapter(
            &self.agent_id,
            &reported_name,
            &agent_version,
            supports_quota,
        );

        let current_thought_level = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            thought_level_config_value(
                st.latest_config_options
                    .as_ref()
                    .or(st.resuming_config_options.as_ref()),
            )
            .map(String::from)
        };
        let claude_meta = self.build_claude_session_meta(
            new_proxy_env.as_ref(),
            state_selected_model.as_deref(),
            current_thought_level.as_deref(),
        );

        let (active_sid, open_meta, replayed_events) = match mode {
            RespawnOpenMode::ExternalSession {
                session_id,
                fork,
                skip_post_fork_replay,
            } => {
                if !fork && !supports_load {
                    if let Some((proxy, tok)) = new_lease.take() {
                        proxy.revoke_token(&tok);
                    }
                    self.terminate_child_process(None).await;
                    return Err(format!(
                        "{reported_name} does not advertise ACP loadSession support"
                    ));
                }
                match self
                    .open_external_session_rpc(ExternalSessionOpenSpec {
                        target_sid: session_id,
                        cwd: &target_cwd,
                        do_fork: fork,
                        supports_load,
                        supports_fork,
                        expected_gen: my_gen,
                        timeout: open_timeout,
                        buffered_replay: true,
                        claude_meta,
                        emit_startup_steps: false,
                        skip_post_fork_replay,
                    })
                    .await
                {
                    Ok((sid, v, replayed)) => (sid, v, replayed),
                    Err(err) => {
                        if let Some((proxy, tok)) = new_lease.take() {
                            proxy.revoke_token(&tok);
                        }
                        self.terminate_child_process(None).await;
                        return Err(err);
                    }
                }
            }
            RespawnOpenMode::SwitchCwd { .. } | RespawnOpenMode::Fresh => {
                let fresh = matches!(mode, RespawnOpenMode::Fresh);
                let mut opened: Option<(String, Value)> = None;
                if supports_load
                    && let RespawnOpenMode::SwitchCwd { prev_session_id: Some(ref old_sid) } = mode
                {
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.set_suppress_replay_updates(true);
                    }
                    let mut params = json!({
                        "sessionId": old_sid,
                        "cwd": target_cwd,
                        "mcpServers": [],
                    });
                    if let Some(ref meta) = claude_meta {
                        params["_meta"] = meta.clone();
                    }
                    let res = self
                        .send_rpc_request_checked(
                            "session/load",
                            params,
                            Some(open_timeout),
                            my_gen,
                            |_| Ok(()),
                        )
                        .await;
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.set_suppress_replay_updates(false);
                    }
                    if let Ok(v) = res {
                        let sid = v
                            .get("sessionId")
                            .or_else(|| v.get("session_id"))
                            .and_then(Value::as_str)
                            .map(String::from)
                            .unwrap_or_else(|| old_sid.clone());
                        opened = Some((sid, v));
                    }
                }
                if let Some((sid, v)) = opened {
                    (sid, v, Vec::new())
                } else {
                    let mut params = json!({
                        "cwd": target_cwd,
                        "mcpServers": [],
                    });
                    if let Some(meta) = claude_meta {
                        params["_meta"] = meta;
                    }
                    match self
                        .send_rpc_request_checked(
                            "session/new",
                            params,
                            Some(open_timeout),
                            my_gen,
                            |_| Ok(()),
                        )
                        .await
                        .and_then(|v| {
                            let sid = v
                                .get("sessionId")
                                .or_else(|| v.get("session_id"))
                                .and_then(Value::as_str)
                                .filter(|sid| !sid.trim().is_empty())
                                .ok_or_else(|| "ACP session/new reply missing sessionId".to_string())?
                                .to_string();
                            if fresh && self.state.lock().unwrap_or_else(|e| e.into_inner())
                                .acp_session_id.as_ref() == Some(&sid)
                            {
                                return Err("ACP session/new reused the current session ID".into());
                            }
                            Ok((sid, v))
                        })
                    {
                        Ok((sid, v)) => (sid, v, Vec::new()),
                        Err(err) => {
                            if let Some((proxy, tok)) = new_lease.take() {
                                proxy.revoke_token(&tok);
                            }
                            self.terminate_child_process(None).await;
                            return Err(err);
                        }
                    }
                }
            }
        };

        if let Err(err) = self
            .sync_opened_session_settings(&active_sid, my_gen, &open_meta, loaded_existing)
            .await
        {
            if let Some((proxy, tok)) = new_lease.take() {
                proxy.revoke_token(&tok);
            }
            self.terminate_child_process(None).await;
            return Err(err);
        }

        let avail_modes = viewer_modes(available_native_modes(open_meta.get("modes")));
        let current_mode = open_meta
            .get("modes")
            .and_then(|m| m.get("currentModeId").or_else(|| m.get("current_mode_id")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let config_options = open_meta
            .get("configOptions")
            .or_else(|| open_meta.get("config_options"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        let models_obj = open_meta.get("models").cloned();

        let mut ready_ev = json!({
            "type": "session_ready",
            "agent_id": self.agent_id,
            "agent_name": reported_name,
            "agent_version": agent_version,
            "acp_session_id": active_sid,
            "cwd": target_cwd,
            "current_mode": current_mode,
            "modes": avail_modes,
            "models": models_obj,
            "config_options": config_options,
            "prompt_capabilities": prompt_caps,
            "capabilities": {
                "attachments": true,
                "queue": true,
                "login_resume": true,
                "subagents": true,
                "sub_term": true,
                "new_session": true,
                "load_session": supports_load,
                "list_sessions": supports_list,
                "fork_session": supports_fork,
            },
        });
        if let Some(ref legacy) = legacy_adapter {
            ready_ev["legacy_adapter"] = legacy.clone();
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.supports_quota_status = supports_quota;
            st.supports_native_subagents = supports_native_subagents;
            st.legacy_adapter = legacy_adapter;
            st.commit_respawn_child_caps(RespawnCaps {
                new_lease: new_lease.take(),
                new_proxy_env: new_proxy_env.take(),
                supports_load,
                supports_list,
                supports_fork,
                prompt_caps,
                current_mode,
                config_options,
                models_obj,
            });
        }
        *self.cwd_canonical.lock().unwrap_or_else(|e| e.into_inner()) = Some(resolved_cwd);
        #[cfg(unix)]
        {
            *self.cwd_dir_fd.lock().unwrap_or_else(|e| e.into_inner()) = Some(cwd_fd);
        }

        let exit_session = self.clone();
        tokio::spawn(async move {
            exit_session.wait_for_exit(my_gen).await;
        });
        if supports_quota {
            self.spawn_refresh_subscription_quota(false);
        }

        Ok((active_sid, open_meta, replayed_events, ready_ev))
    }

    pub(in crate::acp) async fn sync_opened_session_settings(
        &self,
        active_sid: &str,
        child_gen: u64,
        open_meta: &Value,
        loaded_existing: bool,
    ) -> Result<(), String> {
        let mode_restore = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.plan_mode_restore(&self.agent_id, open_meta, loaded_existing)
        };
        let sync_rev = mode_restore.revision;
        if let Some((cfg_id_opt, mode_id)) = &mode_restore.native {
            let mode_res = if let Some(cfg_id) = cfg_id_opt.as_deref() {
                self.send_rpc_request_checked(
                    "session/set_config_option",
                    json!({
                        "sessionId": active_sid,
                        "configId": cfg_id,
                        "value": mode_id,
                    }),
                    Some(Duration::from_secs(6)),
                    child_gen,
                    move |st| {
                        if st.perm_mode_rev != sync_rev {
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
                        "sessionId": active_sid,
                        "modeId": mode_id,
                    }),
                    Some(Duration::from_secs(6)),
                    child_gen,
                    move |st| {
                        if st.perm_mode_rev != sync_rev {
                            return Err("superseded permission mode change".into());
                        }
                        Ok(())
                    },
                )
                .await
            };
            if let Err(err) = mode_res {
                tracing::debug!(sid = %self.id, %err, "agent mode sync on session open failed");
            }
        }

        let (desired_model, reported_model, model_cfg_id, requires_provider_model) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let desired = st.selected_model_id.clone();
            let reported = st.child_settings.model.clone();
            let cfg_id = model_config_option_id(
                acp_config_options(open_meta).or_else(|| st.resume_config_options(loaded_existing)),
            )
            .map(str::to_owned);
            let requires = st.provider_id.is_some()
                && (agent_uses_proxy_model_catalog(&self.agent_id) || self.is_claude_agent());
            (desired, reported, cfg_id, requires)
        };

        let model_reapply_error = if let Some(wanted) = desired_model.as_deref()
            && !reported_model
                .as_deref()
                .is_some_and(|actual| acp_model_matches(&self.agent_id, wanted, actual))
        {
            self.apply_model_rpc_with_config(active_sid, child_gen, wanted, model_cfg_id.as_deref())
                .await
                .err()
        } else {
            None
        };

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.running || st.child_gen != child_gen || st.perm_mode_rev != sync_rev {
            return Err("Agent session state changed during open.".into());
        }
        if let Some(wanted) = desired_model.as_deref() {
            let actual = st.child_settings.model.as_deref();
            let matches = actual.is_some_and(|m| acp_model_matches(&self.agent_id, wanted, m));
            if requires_provider_model && !matches {
                return Err(model_reapply_error.unwrap_or_else(|| {
                    format!(
                        "Agent reported model '{}' instead of '{wanted}'",
                        actual.unwrap_or("unknown")
                    )
                }));
            }
        }
        st.commit_resume_settings(&self.agent_id, &mode_restore, open_meta)?;
        Ok(())
    }

    pub(in crate::acp) async fn switch_provider(self: &Arc<Self>, raw_provider_id: Option<String>) {
        struct SwitchingResetGuard {
            state: Arc<StdMutex<SessionState>>,
        }
        impl Drop for SwitchingResetGuard {
            fn drop(&mut self) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.provider_switching = false;
            }
        }
        let _reset_guard = SwitchingResetGuard {
            state: self.state.clone(),
        };

        let target_pid = raw_provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let resolved_provider = match target_pid.as_deref() {
            Some(pid) => match crate::llm_proxy::resolve_provider_for_agent(pid, &self.agent_id) {
                Ok(p) => Some(p),
                Err(err) => {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": format!("Cannot switch LLM provider: {err}"),
                    }));
                    return;
                }
            },
            None => None,
        };
        let target_default_model = resolved_provider
            .as_ref()
            .and_then(|p| crate::llm_proxy::effective_default_model_for_agent(p, &self.agent_id));

        let mode_guard = self.mode_lock.lock().await;
        let resume_guard = self.resume_lock.lock().await;

        enum SwitchAction {
            Noop(Option<String>),
            RestartResume {
                revoked_lease: Option<(Arc<crate::llm_proxy::LlmProxy>, String)>,
                killed_gen: u64,
            },
            HotSwapLease {
                proxy: Arc<crate::llm_proxy::LlmProxy>,
                token: String,
                provider: Box<crate::llm_proxy::LlmProviderConfig>,
                acp_sid: Option<String>,
                child_gen: u64,
                cur_model: Option<String>,
            },
            Rejected(String),
        }

        let action = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let reuse_qoder = || {
                self.agent_id == "qoder"
                    && target_default_model == st.selected_model_id
                    && st.active_lease.as_ref().zip(resolved_provider.as_ref())
                        .is_some_and(|((proxy, token), next)| proxy.can_reuse_qoder_profile(token, next))
            };
            if !st.running {
                SwitchAction::Rejected("Agent session has exited.".into())
            } else if st.turn_active {
                SwitchAction::Rejected(
                    "Wait for the current turn to finish (or cancel it) before switching provider."
                        .into(),
                )
            } else if !st.queued_prompts.is_empty() {
                SwitchAction::Rejected(
                    "Wait for queued prompts to finish (or cancel them) before switching provider."
                        .into(),
                )
            } else if st.provider_id == target_pid {
                SwitchAction::Noop(st.provider_id.clone())
            } else if (agent_uses_proxy_model_catalog(&self.agent_id) || is_antigravity(&self.agent_id))
                && target_pid.is_some()
                && target_default_model.is_none()
            {
                SwitchAction::Rejected(
                    "Set default_model on the selected LLM provider before switching to it.".into(),
                )
            } else if st.sleeping || (st.supports_load_session && st.acp_session_id.is_some() && !reuse_qoder()) {
                // Even a sleeping session must confirm the target model before we
                // publish or persist a new provider. A failed switch leaves it asleep.
                st.provider_switching = true;
                st.sleeping = true;
                st.pid = 0;
                st.child_gen = st.child_gen.saturating_add(1);
                st.agent_state = "resuming".into();
                st.emit_event(json!({
                    "type": "agent_status",
                    "state": "resuming",
                    "reason": "provider_switch",
                }));
                let killed_gen = st.child_gen;
                let revoked_lease = st.active_lease.take();
                SwitchAction::RestartResume {
                    revoked_lease,
                    killed_gen,
                }
            } else if let (Some(provider), Some((proxy, tok))) =
                (resolved_provider.clone(), st.active_lease.clone())
            {
                SwitchAction::HotSwapLease {
                    proxy,
                    token: tok,
                    provider: Box::new(provider),
                    acp_sid: st.acp_session_id.clone(),
                    child_gen: st.child_gen,
                    cur_model: st.selected_model_id.clone(),
                }
            } else {
                SwitchAction::Rejected(
                    "This agent does not support session/load restart to attach or detach an LLM provider proxy. Start a new session with the desired provider."
                        .into(),
                )
            }
        };

        match action {
            SwitchAction::Rejected(msg) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": msg,
                }));
            }
            SwitchAction::Noop(pid) => {
                self.emit_event(json!({
                    "type": "provider_update",
                    "provider_id": pid,
                }));
            }
            SwitchAction::HotSwapLease {
                proxy,
                token,
                provider,
                acp_sid,
                child_gen,
                cur_model,
            } => {
                let default_model =
                    crate::llm_proxy::effective_default_model_for_agent(&provider, &self.agent_id);
                let prev_provider =
                    match proxy.update_lease_provider_if_compatible(&token, *provider) {
                        Ok(prev) => prev,
                        Err(err) => {
                            self.emit_event(json!({
                                "type": "turn_error",
                                "message": err,
                            }));
                            return;
                        }
                    };
                // If target provider specifies a different default model, the agent
                // MUST accept the model switch — otherwise roll back the lease so
                // requests for the old model are never sent to the new upstream.
                if let Some(ref model_id) = default_model
                    && !cur_model
                        .as_deref()
                        .is_some_and(|actual| acp_model_matches(&self.agent_id, model_id, actual))
                {
                    let model_res = match acp_sid.as_deref() {
                        Some(sid) => self.apply_model_rpc(sid, child_gen, model_id).await,
                        None => Err("Agent session is not ready to switch model during hot-swap.".into()),
                    };
                    if let Err(err) = model_res {
                        proxy.restore_lease_provider(&token, prev_provider);
                        self.emit_event(json!({
                            "type": "turn_error",
                            "message": format!("Provider hot-swap rolled back: failed to apply target model '{model_id}': {err}"),
                        }));
                        return;
                    }
                }
                let committed = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.running || st.child_gen != child_gen || st.sleeping {
                        return;
                    }
                    if let Some(wanted) = default_model.as_deref()
                        && !st.selected_model_id.as_deref().is_some_and(|actual| {
                            acp_model_matches(&self.agent_id, wanted, actual)
                        })
                    {
                        false
                    } else {
                        st.provider_id = target_pid.clone();
                        st.provider_gen = st.provider_gen.saturating_add(1);
                        let model = st.selected_model_id.clone();
                        st.emit_event(json!({
                            "type": "provider_update",
                            "provider_id": target_pid,
                            "model_id": model,
                        }));
                        true
                    }
                };
                if !committed {
                    proxy.restore_lease_provider(&token, prev_provider);
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": "Provider hot-swap rolled back: the current model changed.",
                    }));
                    return;
                }
                let _ = self.persist_to_disk();
            }
            SwitchAction::RestartResume {
                revoked_lease,
                killed_gen,
            } => {
                if let Some((proxy, tok)) = revoked_lease {
                    proxy.revoke_token(&tok);
                }
                self.notify_catalog();
                self.terminate_child_process(Some(killed_gen)).await;
                match self
                    .ensure_awake_locked(
                        &mode_guard,
                        &resume_guard,
                        Some(target_pid.clone()),
                        Some(target_default_model),
                    )
                    .await
                {
                    Ok(_) => {
                        self.set_agent_state("idle");
                        let _ = self.persist_to_disk();
                        drop(resume_guard);
                        drop(mode_guard);
                        drop(_reset_guard);
                        self.drain_next_queued_prompt();
                    }
                    Err(err) => {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "message": format!("Failed to switch provider: {err}"),
                        }));
                        self.set_agent_state("sleeping");
                        let _ = self.persist_to_disk();
                    }
                }
            }
        }
    }

    pub(in crate::acp) async fn restart_with_mode_and_continue(
        self: &Arc<Self>,
        mode: AcpPermissionMode,
        continue_prompt: Option<String>,
    ) {
        let _mode_guard = self.mode_lock.lock().await;
        let can_resume = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                return;
            }
            (st.supports_load_session && st.acp_session_id.is_some()) || st.sleeping
        };
        if !can_resume {
            self.emit_event(json!({
                "type": "turn_error",
                "message": "This agent does not support session/load resume; keeping the running process. Start a new session to use the desired permission mode.",
            }));
            return;
        }
        // Hold the wake locks while replacing the child. Stop admitting prompts
        // before cancelling the old turn, which may itself trigger a queue drain.
        let resume_guard = self.resume_lock.lock().await;
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                return;
            }
            st.perm_mode_rev = st.perm_mode_rev.saturating_add(1);
            st.mode_sync_pending = true;
            st.mode_downgrade_blocked = false;
            st.pending_downgrade_mode = Some(mode);
        }
        let target = self.state.lock().unwrap_or_else(|e| e.into_inner()).interrupt_target();
        if target.is_some() {
            self.cancel_turn_target(target).await;
        }
        let continuation = continue_prompt.as_deref().map(str::trim).filter(|text| !text.is_empty())
            .unwrap_or("请继续刚才未完成的任务。").to_owned();
        if let Err(err) = self.queue_prompt(continuation, Vec::new(), None, true, true) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.mode_sync_pending = false;
            st.mode_downgrade_blocked = true;
            st.emit_event(json!({"type": "turn_error", "message": err}));
            return;
        }
        let (revoked_lease, killed_gen) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                return;
            }
            st.turn_active = false;
            st.autonomous_turn_active = false;
            st.codex_thread_active = false;
            st.turn_cancelled = false;
            st.active_turn_id = None;
            st.sleeping = true;
            st.pid = 0;
            st.child_gen = st.child_gen.saturating_add(1);
            st.agent_state = "resuming".into();
            (st.active_lease.take(), st.child_gen)
        };
        if let Some((proxy, tok)) = revoked_lease {
            proxy.revoke_token(&tok);
        }
        self.terminate_child_process(Some(killed_gen)).await;
        self.set_agent_state("resuming");
        let wake_res = self
            .ensure_awake_locked(&_mode_guard, &resume_guard, None, None)
            .await;
        drop(resume_guard);
        match wake_res {
            Ok(_) => self.drain_next_queued_prompt(),
            Err(err) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": format!("failed to restart agent with permission mode '{}': {err}", mode.as_str()),
                }));
                self.set_agent_state("sleeping");
                let _ = self.persist_to_disk();
            }
        }
    }

    pub(in crate::acp) async fn restart_adapter(self: &Arc<Self>) {
        let _mode_guard = self.mode_lock.lock().await;
        let check = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                return;
            }
            if st.turn_active || st.autonomous_turn_active || st.codex_thread_active {
                Err("Cannot restart adapter while a turn is active. Wait for or cancel the current turn first.".to_string())
            } else if !((st.supports_load_session && st.acp_session_id.is_some()) || st.sleeping) {
                Err("This agent does not support session/load resume; start a new session to use the updated adapter.".to_string())
            } else {
                Ok(())
            }
        };
        if let Err(msg) = check {
            self.emit_event(json!({
                "type": "turn_error",
                "message": msg,
            }));
            return;
        }
        let resume_guard = self.resume_lock.lock().await;
        crate::acp_registry::invalidate_discovery_cache();
        let (was_sleeping, revoked_lease, killed_gen) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                return;
            }
            if st.turn_active || st.autonomous_turn_active || st.codex_thread_active {
                st.emit_event(json!({
                    "type": "turn_error",
                    "message": "Cannot restart adapter while a turn is active. Wait for or cancel the current turn first.",
                }));
                return;
            }
            let was_sleeping = st.sleeping;
            st.sleeping = true;
            st.pid = 0;
            st.child_gen = st.child_gen.saturating_add(1);
            st.agent_state = "resuming".into();
            (was_sleeping, st.active_lease.take(), st.child_gen)
        };
        if let Some((proxy, tok)) = revoked_lease {
            proxy.revoke_token(&tok);
        }
        if !was_sleeping {
            self.terminate_child_process(Some(killed_gen)).await;
        }
        self.set_agent_state("resuming");
        let wake_res = self
            .ensure_awake_locked(&_mode_guard, &resume_guard, None, None)
            .await;
        drop(resume_guard);
        match wake_res {
            Ok(_) => {
                self.set_agent_state("ready");
                self.drain_next_queued_prompt();
            }
            Err(err) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": format!("Failed to restart agent with updated adapter: {err}"),
                }));
                self.set_agent_state("sleeping");
                let _ = self.persist_to_disk();
            }
        }
    }
}
