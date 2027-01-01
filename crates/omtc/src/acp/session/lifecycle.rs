use super::*;

impl AcpSession {
    pub(in crate::acp) async fn run_idle_reaper(self: Arc<Self>) {
        let Some(idle_dur) = idle_sleep_duration() else {
            return;
        };
        let idle_ms = idle_dur.as_millis().min(u64::MAX as u128) as u64;
        let poll_interval = (idle_dur / 2)
            .min(Duration::from_secs(30))
            .max(Duration::from_millis(100));
        loop {
            tokio::time::sleep(poll_interval).await;
            let snapshot = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.running {
                    break;
                }
                // Only auto-sleep agents that advertise ACP `loadSession` so we never
                // discard conversation context for agents that cannot resume by sessionId.
                st.idle_reap_eligible_now(now_ms(), idle_ms)
                    .then_some((st.last_activity_ms, st.child_gen))
            };
            if let Some((last_activity_ms, child_gen)) = snapshot {
                self.sleep_reaped_if_eligible(
                    "idle_timeout",
                    last_activity_ms,
                    child_gen,
                    idle_ms,
                )
                .await;
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn sleep_idle(self: &Arc<Self>) {
        let _ = self.sleep_idle_with_reason("idle_timeout").await;
    }

    pub(crate) async fn sleep_idle_with_reason(self: &Arc<Self>, reason: &str) -> bool {
        self.sleep_guarded(reason, None).await
    }

    /// Final guard for reaper-driven sleep. Re-checks eligibility under the
    /// resume lock against the exact snapshot the planner saw, so a background
    /// task, new activity, queued work, or a respawned child can never race
    /// past the decision and get reaped.
    pub(in crate::acp) async fn sleep_reaped_if_eligible(
        self: &Arc<Self>,
        reason: &str,
        expected_last_activity_ms: u64,
        expected_child_gen: u64,
        idle_ms: u64,
    ) -> bool {
        self.sleep_guarded(
            reason,
            Some((expected_last_activity_ms, expected_child_gen, idle_ms)),
        )
        .await
    }

    /// Shared locked sleep path. Automatic reaping re-validates the planner
    /// snapshot and idle threshold; manual callers (including resume handoff)
    /// keep their own eligibility conditions.
    async fn sleep_guarded(
        self: &Arc<Self>,
        reason: &str,
        reaped: Option<(u64, u64, u64)>,
    ) -> bool {
        let _guard = self.resume_lock.lock().await;
        let now = now_ms();
        let (revoked_lease, killed_gen) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let eligible = match reaped {
                Some((expected_last_activity_ms, expected_child_gen, idle_ms)) => {
                    st.child_gen == expected_child_gen
                        && st.last_activity_ms == expected_last_activity_ms
                        && st.idle_reap_eligible_now(now, idle_ms)
                }
                None => {
                    st.running
                        && !st.sleeping
                        && !st.resuming
                        && !st.keep_alive
                        && !st.turn_active
                        && st.pending_permissions.is_empty()
                        && !st.has_active_background_tasks()
                }
            };
            if !eligible {
                return false;
            }
            st.sleeping = true;
            st.pid = 0;
            st.child_gen = st.child_gen.saturating_add(1);
            st.clear_background_tasks();
            st.agent_state = "sleeping".into();
            (st.active_lease.take(), st.child_gen)
        };
        if let Some((proxy, tok)) = revoked_lease {
            proxy.revoke_token(&tok);
        }
        self.terminate_child_process(Some(killed_gen)).await;
        self.emit_event(json!({
            "type": "agent_status",
            "state": "sleeping",
            "reason": reason,
        }));
        let _ = self.persist_to_disk();
        self.notify_catalog();
        true
    }

    pub(in crate::acp) async fn ensure_awake(self: &Arc<Self>) -> Result<(String, u64), String> {
        // Consistent lock ordering across the entire module: mode_lock -> resume_lock.
        let mode_guard = self.mode_lock.lock().await;
        let resume_guard = self.resume_lock.lock().await;
        self.ensure_awake_locked(&mode_guard, &resume_guard, None, None)
            .await
    }

    pub(in crate::acp) async fn ensure_awake_locked(
        self: &Arc<Self>,
        _mode_guard: &tokio::sync::MutexGuard<'_, ()>,
        _resume_guard: &tokio::sync::MutexGuard<'_, ()>,
        provider_override: Option<Option<String>>,
        model_override: Option<Option<String>>,
    ) -> Result<(String, u64), String> {
        let (prev_sid, wake_cwd) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                return Err("Agent session has exited.".into());
            }
            if !st.sleeping {
                let sid = st
                    .acp_session_id
                    .clone()
                    .ok_or_else(|| "Agent is still initializing; try again in a moment.".to_string())?;
                return Ok((sid, st.child_gen));
            }
            let cur_cwd = st.current_cwd();
            if cur_cwd.trim().is_empty() {
                return Err(
                    "Session working directory is unknown; start a new session instead.".into(),
                );
            }
            st.resuming = true;
            st.resuming_commands = None;
            st.resuming_config_options = None;
            st.child_settings = ChildSettings::default();
            let load_sid = if st.unprompted_local { None } else { st.acp_session_id.clone() };
            (load_sid, cur_cwd)
        };

        // Always re-resolve the agent through the registry before relaunching so a
        // removed custom agent ID is never executed as a raw PATH binary.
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
        let descriptor = match resolved_agent {
            Ok(d) => d,
            Err(e) => {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                return Err(e);
            }
        };
        // Verify and pin the ORIGINAL session cwd without widening to $HOME.
        let resolved_cwd = match resolve_cwd(&wake_cwd) {
            Ok(p) => p,
            Err(e) => {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                return Err(e);
            }
        };
        #[cfg(unix)]
        let cwd_fd = match open_cwd_dir_fd(&resolved_cwd) {
            Ok(fd) => fd,
            Err(e) => {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                return Err(e);
            }
        };
        *self.cwd_canonical.lock().unwrap_or_else(|e| e.into_inner()) = Some(resolved_cwd.clone());
        #[cfg(unix)]
        {
            *self.cwd_dir_fd.lock().unwrap_or_else(|e| e.into_inner()) = Some(cwd_fd);
        }

        let mut new_lease: Option<(Arc<crate::llm_proxy::LlmProxy>, String)> = None;
        let mut new_proxy_env: Option<HashMap<String, String>> = None;
        let mut routed_model = None;
        let (state_provider_id, state_selected_model, confirmed_model, current_thought_level) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let confirmed = st.selected_model_id.as_deref().filter(|model| {
                current_acp_model(st.latest_models.as_ref(), st.latest_config_options.as_ref())
                    == Some(*model)
            });
            let thought = thought_level_config_value(
                st.latest_config_options
                    .as_ref()
                    .or(st.resuming_config_options.as_ref()),
            )
            .map(String::from);
            (
                st.provider_id.clone(),
                st.pending_model_id.clone().or_else(|| st.startup_model_target.clone()).or_else(|| st.selected_model_id.clone()),
                confirmed.map(String::from),
                thought,
            )
        };
        let prev_provider_is_proxy = state_provider_id.is_some();
        let current_provider_id = match &provider_override {
            Some(ov) => ov.clone(),
            None => state_provider_id,
        };
        let mut current_selected_model = match &model_override {
            Some(ov) => ov.clone(),
            None => state_selected_model,
        };
        let mut command = match agent_command(
            &descriptor,
            &self.extra_env,
            &resolved_cwd,
            current_provider_id.is_some(),
        ) {
            Ok(command) => command,
            Err(err) => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .resuming = false;
                return Err(err);
            }
        };
        if let Some(ref pid) = current_provider_id {
            let provider = match crate::llm_proxy::resolve_provider_for_agent(pid, &self.agent_id) {
                Ok(p) => p,
                Err(e) => {
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                    return Err(e);
                }
            };
            let proxy = match crate::llm_proxy::LlmProxy::global().await {
                Ok(p) => p,
                Err(e) => {
                    self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                    return Err(e);
                }
            };
            let retained_model = if provider_override.is_none() {
                confirmed_model.as_deref()
            } else {
                None
            };
            if is_antigravity(&self.agent_id) {
                current_selected_model = crate::llm_proxy::effective_default_model_for_agent(
                    &provider, &self.agent_id,
                );
            } else if agent_uses_proxy_model_catalog(&self.agent_id) {
                current_selected_model = retained_model
                    .filter(|model| model.starts_with("omt-proxy/"))
                    .map(String::from)
                    .or_else(|| {
                        crate::llm_proxy::effective_default_model_for_agent(
                            &provider,
                            &self.agent_id,
                        )
                    });
            }
            let AgentProxyBinding {
                token: tok,
                env: mut proxy_env,
                args: proxy_args,
                routed_model: route,
            } = match proxy.bind_session_lease_for_agent(
                &self.id,
                &self.agent_id,
                provider,
                retained_model,
                command.as_std(),
            ) {
                Ok(lease) => lease,
                Err(err) => {
                    self.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .resuming = false;
                    return Err(err);
                }
            };
            if let Err(error) = crate::acp_registry::configure_codex_proxy_launcher(
                &descriptor.command,
                &[&self.extra_env, &descriptor.env],
                &mut proxy_env,
            ) {
                proxy.revoke_token(&tok);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .resuming = false;
                return Err(error);
            }
            crate::llm_proxy::strip_proxy_env(command.as_std_mut());
            routed_model = route;
            command.envs(&proxy_env).args(proxy_args);
            new_proxy_env = Some(proxy_env);
            new_lease = Some((proxy, tok));
        }
        let revoke_lease = |lease: &mut Option<(Arc<crate::llm_proxy::LlmProxy>, String)>| {
            if let Some((proxy, tok)) = lease.take() {
                proxy.revoke_token(&tok);
            }
        };

        let resume_init_timeout = init_timeout_for_command(&descriptor.command);
        self.emit_startup_step("spawning", "Waking hibernated ACP agent process…");
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                revoke_lease(&mut new_lease);
                self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                return Err(format!(
                    "failed to relaunch ACP agent '{}' ({}): {err}",
                    self.agent_name, descriptor.command
                ));
            }
        };
        let pid = child.id().unwrap_or(0);
        let child_stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                revoke_lease(&mut new_lease);
                self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                return Err("ACP child stdin unavailable".to_string());
            }
        };
        let child_stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                revoke_lease(&mut new_lease);
                self.state.lock().unwrap_or_else(|e| e.into_inner()).resuming = false;
                return Err("ACP child stdout unavailable".to_string());
            }
        };
        let child_stderr = child.stderr.take();

        {
            let mut stdin_guard = self.stdin.lock().await;
            *stdin_guard = Some(child_stdin);
        }
        {
            let mut child_guard = self.child.lock().await;
            *child_guard = Some(child);
        }
        let maybe_gen = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                st.resuming = false;
                None
            } else {
                st.child_gen = st.child_gen.saturating_add(1);
                st.pid = pid;
                st.clear_background_tasks();
                Some(st.child_gen)
            }
        };
        let Some(my_gen) = maybe_gen else {
            revoke_lease(&mut new_lease);
            self.terminate_child_process(None).await;
            return Err("Agent session has exited.".into());
        };

        let stderr_task = self.monitor_stderr(child_stderr, my_gen);
        let reader_session = self.clone();
        tokio::spawn(async move {
            reader_session.run_stdout_loop(child_stdout, my_gen, routed_model).await;
        });

        self.emit_startup_step("initializing", "Re-handshaking ACP protocol…");
        let init_res = self
            .send_rpc_request_checked(
                "initialize",
                self.initialize_params(),
                Some(resume_init_timeout),
                my_gen,
                |_| Ok(()),
            )
            .await;
        let init_val = match init_res {
            Ok(v) => v,
            Err(err) => {
                let err = startup_issue(stderr_task).await.map_or(err, |issue| issue.message);
                let bumped_gen = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.child_gen = st.child_gen.saturating_add(1);
                    st.resuming = false;
                    st.pid = 0;
                    st.child_gen
                };
                revoke_lease(&mut new_lease);
                self.terminate_child_process(Some(bumped_gen)).await;
                return Err(err);
            }
        };
        let init_caps = init_val
            .get("agentCapabilities")
            .or_else(|| init_val.get("agent_capabilities"));
        let (supports_load, supports_list, supports_fork) = parse_session_capabilities(init_caps);
        let supports_quota = parse_quota_capability(init_caps);
        let supports_native_subagents = parse_native_subagents_capability(&init_val, init_caps);
        let resumed_prompt_caps = parse_prompt_capabilities(&init_val, init_caps);
        let resumed_agent_info = init_val
            .get("agentInfo")
            .or_else(|| init_val.get("agent_info"));
        let resumed_agent_version = resumed_agent_info
            .and_then(|i| i.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let resumed_agent_name = resumed_agent_info
            .and_then(|i| i.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&self.agent_name)
            .to_string();
        let resumed_legacy_adapter = detect_legacy_claude_adapter(
            &self.agent_id,
            &resumed_agent_name,
            &resumed_agent_version,
            supports_quota,
        );

        let resumed_meta: Value;
        let mut codex_forked_for_provider = false;
        let open_timeout = session_open_timeout(&self.agent_id, resume_init_timeout, configured_init_timeout());
        let active_sid = if let Some(old_sid) = prev_sid.as_deref() {
            let codex_cross_provider = self.agent_id.eq_ignore_ascii_case("codex")
                && provider_override.is_some()
                && prev_provider_is_proxy != current_provider_id.is_some();
            if self.agent_id.eq_ignore_ascii_case("codex") && current_provider_id.is_none() {
                crate::acp_history_replay::sanitize_codex_rollout_reasoning_content(old_sid);
            }
            self.emit_startup_step(
                "opening_session",
                if codex_cross_provider && supports_fork {
                    "Forking Codex conversation onto the new provider…"
                } else {
                    "Restoring ACP conversation context…"
                },
            );
            let mut load_params = json!({
                "sessionId": old_sid,
                "cwd": wake_cwd,
                "mcpServers": [],
            });
            if let Some(meta) = self.build_claude_session_meta(
                new_proxy_env.as_ref(),
                current_selected_model.as_deref(),
                current_thought_level.as_deref(),
            ) {
                load_params["_meta"] = meta;
            }
            // Codex `thread/resume` (`session/load`) forbids changing `model_provider`
            // (e.g. default `openai` <-> 3rd-party `omt_proxy`), while `session/fork`
            // creates a new thread bound to the target provider with full prior context.
            let open_res = if codex_cross_provider && supports_fork {
                self.send_rpc_request_checked(
                    "session/fork",
                    load_params,
                    Some(open_timeout),
                    my_gen,
                    |_| Ok(()),
                )
                .await
                .map(|v| {
                    let sid = v
                        .get("sessionId")
                        .or_else(|| v.get("session_id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| old_sid.to_string());
                    (sid, v, true)
                })
            } else {
                let first = self
                    .send_rpc_request_checked(
                        "session/load",
                        load_params.clone(),
                        Some(open_timeout),
                        my_gen,
                        |_| Ok(()),
                    )
                    .await;
                match first {
                    Ok(v) => Ok((old_sid.to_string(), v, false)),
                    Err(err)
                        if self.agent_id.eq_ignore_ascii_case("codex")
                            && supports_fork
                            && crate::acp_history_replay::is_codex_model_provider_mismatch_error(&err) =>
                    {
                        tracing::info!(
                            sid = %self.id,
                            old_sid = %old_sid,
                            "Codex session/load hit model_provider_mismatch on wake; retrying via session/fork"
                        );
                        self.send_rpc_request_checked(
                            "session/fork",
                            load_params,
                            Some(open_timeout),
                            my_gen,
                            |_| Ok(()),
                        )
                        .await
                        .map(|v| {
                            let sid = v
                                .get("sessionId")
                                .or_else(|| v.get("session_id"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty())
                                .map(String::from)
                                .unwrap_or_else(|| old_sid.to_string());
                            (sid, v, true)
                        })
                    }
                    Err(err) => Err(err),
                }
            };
            match open_res {
                Ok((sid, v, forked)) => {
                    resumed_meta = v;
                    codex_forked_for_provider = forked;
                    sid
                }
                Err(err) => {
                    // Never silently wipe conversation context with `session/new`:
                    // keep `sleeping = true` and `acp_session_id = Some(old_sid)` so user can retry.
                    let bumped_gen = {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.child_gen = st.child_gen.saturating_add(1);
                        st.resuming = false;
                        st.pid = 0;
                        st.child_gen
                    };
                    revoke_lease(&mut new_lease);
                    self.terminate_child_process(Some(bumped_gen)).await;
                    return Err(format!("ACP session/load failed for {old_sid}: {err}"));
                }
            }
        } else {
            let mut new_params = json!({
                "cwd": wake_cwd,
                "mcpServers": [],
            });
            if let Some(meta) = self.build_claude_session_meta(
                new_proxy_env.as_ref(),
                current_selected_model.as_deref(),
                current_thought_level.as_deref(),
            ) {
                new_params["_meta"] = meta;
            }
            let new_res = self
                .send_rpc_request_checked(
                    "session/new",
                    new_params,
                    Some(open_timeout),
                    my_gen,
                    |_| Ok(()),
                )
                .await;
            match new_res {
                Ok(v) => match v
                    .get("sessionId")
                    .or_else(|| v.get("session_id"))
                    .and_then(Value::as_str)
                {
                    Some(s) => {
                        let s = s.to_string();
                        resumed_meta = v;
                        s
                    }
                    None => {
                        let bumped_gen = {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.child_gen = st.child_gen.saturating_add(1);
                            st.resuming = false;
                            st.pid = 0;
                            st.child_gen
                        };
                        revoke_lease(&mut new_lease);
                        self.terminate_child_process(Some(bumped_gen)).await;
                        return Err("ACP session/new reply missing sessionId".to_string());
                    }
                },
                Err(err) => {
                    let bumped_gen = {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.child_gen = st.child_gen.saturating_add(1);
                        st.resuming = false;
                        st.pid = 0;
                        st.child_gen
                    };
                    revoke_lease(&mut new_lease);
                    self.terminate_child_process(Some(bumped_gen)).await;
                    return Err(err);
                }
            }
        };

        let mode_restore = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.plan_mode_restore(&self.agent_id, &resumed_meta, prev_sid.is_some())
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
                    my_gen,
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
                    my_gen,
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
                tracing::debug!(sid = %self.id, %err, "agent mode sync on wake failed");
            }
        }

        let (reported_model, model_cfg_id) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.child_settings.model.clone(),
                model_config_option_id(st.resume_config_options(prev_sid.is_some()))
                    .map(str::to_owned),
            )
        };
        let desired_model = current_selected_model.as_deref();
        let requires_provider_model = provider_override.is_some()
            || (current_provider_id.is_some()
                && (agent_uses_proxy_model_catalog(&self.agent_id) || self.is_claude_agent()));
        let model_reapply_error = if let Some(wanted) = desired_model
            && !reported_model
                .as_deref()
                .is_some_and(|actual| acp_model_matches(&self.agent_id, wanted, actual))
        {
            self.apply_model_rpc_with_config(&active_sid, my_gen, wanted, model_cfg_id.as_deref())
                .await
                .err()
        } else {
            None
        };

        // Re-apply an enabled speed tier (e.g. Codex `fast-mode` / `ultrafast-mode`)
        // across idle-sleep wake when the user toggled it before sleeping and the
        // resumed child defaulted back to off.
        let desired_speed_restore = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            speed_config_restore_target(
                st.latest_config_options.as_ref(),
                st.resuming_config_options.as_ref(),
            )
        };
        if let Some((speed_cfg_id, speed_val)) = desired_speed_restore
            && let Err(err) = self
                .send_rpc_request_checked(
                    "session/set_config_option",
                    json!({
                        "sessionId": active_sid,
                        "configId": speed_cfg_id,
                        "value": speed_val,
                    }),
                    Some(Duration::from_secs(6)),
                    my_gen,
                    |_| Ok(()),
                )
                .await
        {
            tracing::debug!(sid = %self.id, %err, "agent speed config restore on wake failed");
        }

        // Commit the resumed child as active ONLY after `initialize` + `session/load`
        // + mode confirmation succeed, and ONLY then start `wait_for_exit(my_gen)`
        // so a failed resume can never permanently mark the logical session `exited`.
        let mut replaced_lease: Option<(Arc<crate::llm_proxy::LlmProxy>, String)> = None;
        let committed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let previous_model = st.selected_model_id.clone();
            if !st.running || st.child_gen != my_gen || st.perm_mode_rev != sync_rev {
                st.resuming = false;
                Err("Agent session has exited.".into())
            } else if let Err(err) = (|| {
                if let Some(wanted) = desired_model {
                    let actual = st.child_settings.model.as_deref();
                    let matches = actual.is_some_and(|model| {
                        acp_model_matches(&self.agent_id, wanted, model)
                    });
                    if actual.is_none() || (requires_provider_model && !matches) {
                        return Err(model_reapply_error.clone().unwrap_or_else(|| {
                            format!(
                                "Agent reported model '{}' instead of '{wanted}'",
                                actual.unwrap_or("unknown")
                            )
                        }));
                    }
                }
                st.commit_resume_settings(&self.agent_id, &mode_restore, &resumed_meta)
            })() {
                st.child_gen = st.child_gen.saturating_add(1);
                st.resuming = false;
                st.pid = 0;
                Err(err)
            } else {
                st.pending_model_id = None;
                st.startup_model_target = st.child_settings.model.clone();
                st.sleeping = false;
                st.resuming = false;
                replaced_lease = st.active_lease.take();
                st.active_lease = new_lease.take();
                st.active_proxy_env = new_proxy_env.take();
                let provider_changed = provider_override.as_ref()
                    .is_some_and(|pid| *pid != st.provider_id);
                if let Some(ov_pid) = provider_override && provider_changed {
                    st.latest_usage = None;
                    st.provider_id = ov_pid;
                    st.provider_gen = st.provider_gen.saturating_add(1);
                }
                st.supports_load_session = supports_load;
                st.supports_list_sessions = supports_list;
                st.supports_fork_session = supports_fork;
                st.supports_quota_status = supports_quota;
                st.supports_native_subagents = supports_native_subagents;
                st.legacy_adapter = resumed_legacy_adapter.clone();
                if resumed_prompt_caps.is_some() {
                    st.prompt_capabilities = resumed_prompt_caps.clone();
                }
                st.acp_session_id = Some(active_sid.clone());
                st.last_activity_ms = now_ms();
                let mut ready_ev = json!({
                    "type": "session_ready",
                    "agent_id": self.agent_id,
                    "agent_name": resumed_agent_name,
                    "agent_version": resumed_agent_version,
                    "acp_session_id": active_sid,
                    "cwd": st.current_cwd(),
                    "current_mode": st.latest_mode.clone().unwrap_or_default(),
                    "modes": mode_restore.legacy_modes,
                    "models": st.latest_models,
                    "config_options": st.latest_config_options.clone().unwrap_or_else(|| json!([])),
                    "prompt_capabilities": st.prompt_capabilities,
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
                if let Some(ref legacy) = resumed_legacy_adapter {
                    ready_ev["legacy_adapter"] = legacy.clone();
                }
                st.ready_event = Some(ready_ev.clone());
                st.emit_event(ready_ev);
                if provider_changed {
                    let event = json!({
                        "type": "provider_update",
                        "provider_id": st.provider_id,
                        "model_id": st.selected_model_id,
                    });
                    st.emit_event(event);
                    if codex_forked_for_provider {
                        st.emit_event(json!({
                            "type": "system_notice",
                            "text": "Codex forked this conversation onto the new provider while preserving prior context.",
                        }));
                    }
                }
                if provider_changed || st.selected_model_id != previous_model {
                    let event = json!({"type": "model_update", "model_id": st.selected_model_id});
                    st.emit_event(event);
                }
                if let Some(commands) = st.resuming_commands.take() {
                    st.publish_commands(commands);
                }
                Ok(())
            }
        };
        if let Some((proxy, tok)) = replaced_lease {
            proxy.revoke_token(&tok);
        }
        if let Err(err) = committed {
            revoke_lease(&mut new_lease);
            self.terminate_child_process(None).await;
            return Err(err);
        }
        let exit_session = self.clone();
        tokio::spawn(async move {
            exit_session.wait_for_exit(my_gen).await;
        });
        self.ensure_idle_reaper_started();
        let _ = self.persist_to_disk();
        if let Some(err) = model_reapply_error {
            tracing::debug!(sid = %self.id, %err, "using the agent-reported model on wake");
        }
        self.notify_catalog();
        if supports_quota {
            self.spawn_refresh_subscription_quota(false);
        }
        let pending_rename = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_agent_rename
            .take();
        if let Some(pending_name) = pending_rename {
            let sess = self.clone();
            tokio::spawn(async move {
                sess.handle_rename_session(pending_name).await;
            });
        }
        Ok((active_sid, my_gen))
    }

    pub(in crate::acp) async fn terminate_child_process(&self, expected_gen: Option<u64>) {
        let mut guard = self.child.lock().await;
        if let Some(want_gen) = expected_gen {
            let cur_gen = self.state.lock().unwrap_or_else(|e| e.into_inner()).child_gen;
            if cur_gen != want_gen {
                return;
            }
        }
        #[cfg(unix)]
        let live_pid = guard.as_ref().and_then(|c| c.id()).unwrap_or(0);
        if let Ok(mut stdin_guard) =
            tokio::time::timeout(Duration::from_millis(200), self.stdin.lock()).await
        {
            *stdin_guard = None;
        }
        if let Some(child) = guard.as_mut() {
            // Claude writes the last turn to its session file asynchronously.
            // Give the adapter a chance to flush on stdin EOF before termination.
            if self.is_claude_agent() && expected_gen.is_some()
                && self.state.lock().unwrap_or_else(|e| e.into_inner()).provider_switching
            {
                let _ = tokio::time::timeout(Duration::from_millis(800), child.wait()).await;
            }
            #[cfg(unix)]
            if live_pid > 0 {
                unsafe {
                    libc::kill(-(live_pid as libc::pid_t), libc::SIGTERM);
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(400), child.wait()).await;
            #[cfg(unix)]
            if live_pid > 0 {
                unsafe {
                    libc::kill(-(live_pid as libc::pid_t), libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            *guard = None;
            self.state.lock().unwrap_or_else(|e| e.into_inner()).pid = 0;
        }
    }

    pub(in crate::acp) fn finalize_exited(&self, code: i32) {
        self.login.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (pending, revoked_lease) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.exit_emitted {
                return;
            }
            st.exit_emitted = true;
            st.running = false;
            st.sleeping = false;
            st.resuming = false;
            st.pid = 0;
            st.turn_active = false;
            st.turn_cancelled = true;
            st.exit_code = Some(code);
            st.agent_state = "exited".into();
            st.clear_background_tasks();
            (
                std::mem::take(&mut st.pending_permissions),
                st.active_lease.take(),
            )
        };
        for (_, perm) in pending {
            let _ = perm.tx.send(PermissionDecision::Cancelled);
        }
        if let Ok(mut stdin_guard) = self.stdin.try_lock() {
            *stdin_guard = None;
        }
        if let Some((proxy, tok)) = revoked_lease {
            proxy.revoke_token(&tok);
        }
        self.emit_event(json!({
            "type": "agent_status",
            "state": "exited",
            "exit_code": code,
        }));
        let _ = self.persist_to_disk();
        self.notify_catalog();
    }

    pub(in crate::acp) async fn wait_for_exit(self: Arc<Self>, my_gen: u64) {
        loop {
            {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.child_gen != my_gen || !st.running || st.resuming {
                    break;
                }
            }
            let status_opt = {
                let mut guard = self.child.lock().await;
                match guard.as_mut() {
                    Some(child) => match child.try_wait() {
                        Ok(Some(status)) => {
                            *guard = None;
                            Some(status.code().unwrap_or(-1))
                        }
                        Ok(None) => None,
                        Err(_) => {
                            *guard = None;
                            Some(-1)
                        }
                    },
                    None => Some(-1),
                }
            };
            if let Some(code) = status_opt {
                let outcome = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen != my_gen || st.resuming {
                        None
                    } else if !st.explicit_kill && st.acp_session_id.is_some() {
                        // Unexpected child exit while a resumable `acp_session_id` exists:
                        // transition to `sleeping` so opening or messaging the session
                        // resumes cleanly via `session/load` instead of trapping in `exited`.
                        st.sleeping = true;
                        st.pid = 0;
                        st.turn_active = false;
                        st.turn_cancelled = false;
                        st.active_turn_id = None;
                        st.agent_state = "sleeping".into();
                        st.child_gen = st.child_gen.saturating_add(1);
                        st.clear_background_tasks();
                        Some((
                            false,
                            std::mem::take(&mut st.pending_permissions),
                            st.active_lease.take(),
                        ))
                    } else {
                        Some((true, HashMap::new(), None))
                    }
                };
                if let Some((fatal, pending, revoked_lease)) = outcome {
                    if fatal {
                        self.finalize_exited(code);
                    } else {
                        for (_, perm) in pending {
                            let _ = perm.tx.send(PermissionDecision::Cancelled);
                        }
                        if let Ok(mut stdin_guard) = self.stdin.try_lock() {
                            *stdin_guard = None;
                        }
                        if let Some((proxy, tok)) = revoked_lease {
                            proxy.revoke_token(&tok);
                        }
                        self.emit_event(json!({
                            "type": "agent_status",
                            "state": "sleeping",
                        }));
                        let _ = self.persist_to_disk();
                        self.notify_catalog();
                    }
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub(crate) async fn kill(&self) {
        // Mark cancelled immediately so any in-flight `ensure_awake()` or turn sees it,
        // then acquire `resume_lock` so we never race ahead of a respawning child.
        {
            let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.explicit_kill = true;
            st.turn_cancelled = true;
            st.running = false;
            st.sleeping = false;
            st.queued_prompts.clear();
            st.prompt_dispatch = None;
            st.child_gen = st.child_gen.saturating_add(1);
            st.clear_background_tasks();
        }
        let _guard = self.resume_lock.lock().await;
        self.close_sub_term();
        self.terminate_child_process(None).await;
        self.finalize_exited(-1);
    }

    pub(in crate::acp) async fn hibernate_for_shutdown(&self) {
        self.close_sub_term();
        let (revoked_lease, pending_ids) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.turn_cancelled = true;
            st.resuming = false;
            st.pid = 0;
            st.turn_active = false;
            st.active_turn_id = None;
            if !st.explicit_kill {
                st.sleeping = true;
                st.agent_state = "sleeping".into();
            }
            st.child_gen = st.child_gen.saturating_add(1);
            st.clear_background_tasks();
            self.dispatch_changed.notify_one();
            let pending = std::mem::take(&mut st.pending_permissions);
            let ids: Vec<String> = pending.keys().cloned().collect();
            for (_, p) in pending {
                let _ = p.tx.send(PermissionDecision::Cancelled);
            }
            (st.active_lease.take(), ids)
        };
        for rid in pending_ids {
            self.emit_event(json!({
                "type": "permission_resolved",
                "request_id": rid,
                "outcome": "cancelled",
            }));
        }
        let _ = self.persist_to_disk();
        let _guard = self.resume_lock.lock().await;
        if let Some((proxy, tok)) = revoked_lease {
            proxy.revoke_token(&tok);
        }
        self.terminate_child_process(None).await;
    }

    pub(in crate::acp) fn ensure_idle_reaper_started(self: &Arc<Self>) {
        // The holder starts one reaper for all indexed sessions.
        if self.catalog.is_some() {
            return;
        }
        let should_spawn = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.idle_reaper_started || !st.running {
                false
            } else {
                st.idle_reaper_started = true;
                true
            }
        };
        if should_spawn {
            let reaper_session = self.clone();
            tokio::spawn(async move {
                reaper_session.run_idle_reaper().await;
            });
        }
    }

    pub(in crate::acp) fn wake_if_needed(self: &Arc<Self>) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.running
            && st.sleeping
            && !st.resuming
            && !st.turn_active
            && !self.wake_task_active.swap(true, Ordering::AcqRel)
        {
            let session = self.clone();
            tokio::spawn(async move {
                session.wake_for_viewer().await;
                session.wake_task_active.store(false, Ordering::Release);
            });
        }
    }

    pub(in crate::acp) async fn wake_for_viewer(self: &Arc<Self>) {
        let should_start = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.running && st.sleeping && !st.resuming && !st.turn_active {
                if st.agent_state != "resuming" {
                    st.agent_state = "resuming".to_string();
                    st.emit_event(json!({
                        "type": "agent_status",
                        "state": "resuming",
                    }));
                }
                true
            } else {
                false
            }
        };
        if !should_start {
            return;
        }
        self.notify_catalog();
        match self.ensure_awake().await {
            Ok((_acp_sid, woken_gen)) => {
                let changed = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.running
                        && !st.sleeping
                        && st.child_gen == woken_gen
                        && !st.turn_active
                        && st.pending_permissions.is_empty()
                        && st.agent_state != "idle"
                    {
                        st.agent_state = "idle".to_string();
                        st.emit_event(json!({
                            "type": "agent_status",
                            "state": "idle",
                        }));
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.notify_catalog();
                }
                let _ = self.persist_to_disk();
                self.drain_next_queued_prompt();
            }
            Err(err) => {
                tracing::debug!(sid = %self.id, %err, "lazy viewer wake failed; staying sleeping");
                let changed = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.queued_prompts.is_empty() {
                        st.emit_event(json!({
                            "type": "turn_error",
                            "message": format!("failed to wake agent for queued prompts: {err}"),
                        }));
                    }
                    if !st.turn_active && st.pending_permissions.is_empty() && (st.sleeping || !st.running) {
                        let next = if st.running { "sleeping" } else { "exited" };
                        if st.agent_state != next {
                            st.agent_state = next.to_string();
                            st.emit_event(json!({
                                "type": "agent_status",
                                "state": next,
                            }));
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if changed {
                    self.notify_catalog();
                }
                let _ = self.persist_to_disk();
            }
        }
    }
}
