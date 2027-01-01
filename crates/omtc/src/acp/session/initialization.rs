use super::*;

impl AcpSession {
    pub(in crate::acp) fn is_claude_agent(&self) -> bool {
        is_claude_agent_id(&self.agent_id)
    }

    pub(in crate::acp) fn build_claude_session_meta(
        &self,
        proxy_env: Option<&HashMap<String, String>>,
        selected_model: Option<&str>,
        thought_level: Option<&str>,
    ) -> Option<Value> {
        if !self.is_claude_agent() {
            return None;
        }
        let mut claude_options = serde_json::Map::new();
        let mut proxy_sets_effort = false;
        if let Some(penv) = proxy_env.filter(|m| !m.is_empty()) {
            let mut settings_obj = serde_json::Map::new();
            let mut env_map = serde_json::Map::new();
            // Allowlist only loopback proxy routing + virtual credentials + vetted
            // non-secret Claude Code tuning knobs so arbitrary extra_env never leaks
            // into ACP session metadata.
            const ALLOWED_CLAUDE_PROXY_KEYS: &[&str] = &[
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_MODEL",
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            ];
            for (k, v) in penv {
                let upper = k.trim().to_ascii_uppercase();
                if upper == "CLAUDE_CODE_EFFORT_LEVEL" && !v.trim().is_empty() {
                    proxy_sets_effort = true;
                }
                if ALLOWED_CLAUDE_PROXY_KEYS.contains(&upper.as_str())
                    || crate::llm_proxy::is_safe_agent_env_passthrough(k)
                {
                    env_map.insert(k.clone(), Value::String(v.clone()));
                }
            }
            // Explicitly clear ANTHROPIC_CUSTOM_HEADERS in --settings so a user's
            // ~/.claude/settings.json cannot re-inject another provider's real headers.
            env_map.insert("ANTHROPIC_CUSTOM_HEADERS".into(), Value::String(String::new()));
            settings_obj.insert("env".into(), Value::Object(env_map));
            let model = selected_model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| penv.get("ANTHROPIC_MODEL").map(String::as_str).filter(|s| !s.is_empty()));
            if let Some(m) = model {
                settings_obj.insert("model".into(), Value::String(m.to_string()));
            }
            if let Ok(settings_json) = serde_json::to_string(&Value::Object(settings_obj)) {
                claude_options.insert(
                    "extraArgs".into(),
                    json!({ "settings": settings_json }),
                );
            }
        }
        if let Some(level) = thought_level.map(str::trim).filter(|s| !s.is_empty())
            && !proxy_sets_effort
        {
            claude_options.insert("effort".into(), Value::String(level.to_string()));
        }
        if claude_options.is_empty() {
            return None;
        }
        Some(json!({
            "claudeCode": {
                "options": Value::Object(claude_options)
            }
        }))
    }

    pub(in crate::acp) fn build_claude_session_meta_from_state(&self) -> Option<Value> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let thought_level = thought_level_config_value(
            st.latest_config_options
                .as_ref()
                .or(st.resuming_config_options.as_ref()),
        );
        self.build_claude_session_meta(
            st.active_proxy_env.as_ref(),
            st.selected_model_id.as_deref(),
            thought_level,
        )
    }

    pub(in crate::acp) fn emit_startup_step(&self, phase: &str, detail: impl Into<String>) {
        let ev = json!({
            "type": "startup_step",
            "phase": phase,
            "detail": truncate_str(&detail.into(), 320),
        });
        let step = AcpWireEvent::new(0, ev);
        let bytes = Arc::new(step.encode());
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.publish_startup_step(step, bytes);
    }

    async fn run_replay_rpc(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        expected_gen: u64,
        buffered_replay: bool,
    ) -> (Result<Value, String>, Vec<Value>, bool) {
        let history_before = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = st.history.len();
            st.begin_history_replay(buffered_replay);
            before
        };
        let res = self
            .send_rpc_request_checked(method, params, Some(timeout), expected_gen, |_| Ok(()))
            .await;
        let (replayed, history_after) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let events = st.finish_history_replay();
            (events, st.history.len())
        };
        let has_replayed = if buffered_replay {
            !replayed.is_empty()
        } else {
            history_after > history_before
        };
        (res, replayed, has_replayed)
    }

    async fn try_wait_codex_writer_lock(
        &self,
        target_sid: &str,
        raw_err: &str,
        emit_startup_steps: bool,
    ) -> Result<(), String> {
        use crate::acp_history_replay::{
            CodexLockHolder, codex_writer_lock_path, inspect_codex_lock_holder,
            wait_for_codex_writer_lock_release,
        };

        let Some(lock_path) = codex_writer_lock_path(target_sid) else {
            return Err(raw_err.to_string());
        };
        match inspect_codex_lock_holder(&lock_path) {
            CodexLockHolder::Unlocked => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok(())
            }
            CodexLockHolder::OtherProcess { pid, cmdline } => {
                let summary = if cmdline.is_empty() {
                    format!("PID {pid}")
                } else {
                    format!("PID {pid}: {}", truncate_str(&cmdline, 120))
                };
                Err(format!(
                    "{raw_err} (Writer lock is held by {summary}. Close that session/process or use Fork instead.)"
                ))
            }
            CodexLockHolder::ManagedDaemon { pid } => {
                // Codex app-server --managed-daemon keeps unsubscribed idle threads
                // locked for up to 60s after CLI exit before shutting them down.
                let notice = format!(
                    "Codex background daemon (PID {pid}) still holds the session lock (up to 60s after CLI exit); waiting for release…"
                );
                if emit_startup_steps {
                    self.emit_startup_step("opening_session", notice);
                } else {
                    self.emit_event(json!({ "type": "system_notice", "text": notice }));
                }
                let released = wait_for_codex_writer_lock_release(
                    &lock_path,
                    Duration::from_secs(65),
                    Duration::from_secs(1),
                    || !self.state.lock().unwrap_or_else(|e| e.into_inner()).running,
                )
                .await;
                if released {
                    Ok(())
                } else {
                    Err(format!(
                        "{raw_err} (Codex background daemon PID {pid} did not release the lock within 65s. Close the session in the other Codex client or use Fork instead.)"
                    ))
                }
            }
            CodexLockHolder::Unknown => {
                let notice = "Codex session lock is currently held; waiting briefly for background daemon release…";
                if emit_startup_steps {
                    self.emit_startup_step("opening_session", notice);
                } else {
                    self.emit_event(json!({ "type": "system_notice", "text": notice }));
                }
                let released = wait_for_codex_writer_lock_release(
                    &lock_path,
                    Duration::from_secs(65),
                    Duration::from_secs(1),
                    || !self.state.lock().unwrap_or_else(|e| e.into_inner()).running,
                )
                .await;
                if released {
                    Ok(())
                } else {
                    Err(format!(
                        "{raw_err} (Lock remained held after waiting. Close the other Codex client or use Fork instead.)"
                    ))
                }
            }
        }
    }

    pub(in crate::acp) async fn close_acp_session_best_effort(&self, old_sid: &str, expected_gen: u64) {
        let res = self
            .send_rpc_request_checked(
                "session/close",
                json!({ "sessionId": old_sid }),
                Some(Duration::from_secs(3)),
                expected_gen,
                |_| Ok(()),
            )
            .await;
        if let Err(err) = res {
            tracing::debug!(
                sid = %self.id,
                old_acp_sid = %old_sid,
                %err,
                "best-effort session/close after switching external session did not succeed"
            );
        }
    }

    pub(in crate::acp) async fn open_external_session_rpc(
        &self,
        spec: ExternalSessionOpenSpec<'_>,
    ) -> Result<(String, Value, Vec<Value>), String> {
        let mut params = json!({
            "sessionId": spec.target_sid,
            "cwd": spec.cwd,
            "mcpServers": [],
        });
        if let Some(ref meta) = spec.claude_meta {
            params["_meta"] = meta.clone();
        }
        let mut effective_fork = spec.do_fork;
        let rpc_method = if effective_fork {
            "session/fork"
        } else {
            "session/load"
        };

        if self.agent_id.eq_ignore_ascii_case("codex")
            && self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .provider_id
                .is_none()
        {
            crate::acp_history_replay::sanitize_codex_rollout_reasoning_content(&spec.target_sid);
        }

        let (mut res, mut replayed, mut has_replayed) = self
            .run_replay_rpc(
                rpc_method,
                params.clone(),
                spec.timeout,
                spec.expected_gen,
                spec.buffered_replay,
            )
            .await;

        if !effective_fork
            && self.agent_id.eq_ignore_ascii_case("codex")
            && let Err(ref err) = res
            && crate::acp_history_replay::is_codex_active_writer_error(err)
        {
            self.try_wait_codex_writer_lock(&spec.target_sid, err, spec.emit_startup_steps)
                .await?;
            let retry = self
                .run_replay_rpc(
                    rpc_method,
                    params.clone(),
                    spec.timeout,
                    spec.expected_gen,
                    spec.buffered_replay,
                )
                .await;
            res = retry.0;
            replayed = retry.1;
            has_replayed = retry.2;
        }

        // Codex refuses `session/load` (`thread/resume`) across different
        // `model_provider`s (e.g. default `openai` -> 3rd-party `omt_proxy`),
        // but `session/fork` (`thread/fork`) cleanly branches onto the new
        // provider with full context inherited.
        if !effective_fork
            && spec.supports_fork
            && self.agent_id.eq_ignore_ascii_case("codex")
            && let Err(ref err) = res
            && crate::acp_history_replay::is_codex_model_provider_mismatch_error(err)
        {
            tracing::info!(
                sid = %self.id,
                target_sid = %spec.target_sid,
                "Codex session/load rejected cross-provider resume; falling back to session/fork"
            );
            if spec.emit_startup_steps {
                self.emit_startup_step(
                    "opening_session",
                    "Forking Codex session onto selected provider…",
                );
            }
            effective_fork = true;
            let retry = self
                .run_replay_rpc(
                    "session/fork",
                    params,
                    spec.timeout,
                    spec.expected_gen,
                    spec.buffered_replay,
                )
                .await;
            res = retry.0;
            replayed = retry.1;
            has_replayed = retry.2;
        }

        let mut reply = res?;
        let raw_sid = reply
            .get("sessionId")
            .or_else(|| reply.get("session_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let resolved_sid = if effective_fork {
            match raw_sid {
                Some(sid) if sid != spec.target_sid => sid,
                Some(_) => {
                    return Err(
                        "ACP session/fork returned the unchanged source sessionId".into(),
                    );
                }
                None => {
                    return Err("ACP session/fork reply missing sessionId".into());
                }
            }
        } else {
            raw_sid.unwrap_or_else(|| spec.target_sid.clone())
        };

        if effective_fork && spec.skip_post_fork_replay {
            // Local OMT parent archive (or preserved in-place history) already
            // covers pre-fork history without copying or truncating it.
            replayed.clear();
        } else if effective_fork && !has_replayed {
            // ACP session/fork creates the branch without replaying prior messages.
            // Follow up with session/load on the new branch (or read-only fallback)
            // so the user immediately sees the inherited conversation history.
            if spec.supports_load {
                if spec.emit_startup_steps {
                    self.emit_startup_step(
                        "opening_session",
                        "Loading conversation history for forked session…",
                    );
                }
                let mut load_params = json!({
                    "sessionId": resolved_sid,
                    "cwd": spec.cwd,
                    "mcpServers": [],
                });
                if let Some(ref meta) = spec.claude_meta {
                    load_params["_meta"] = meta.clone();
                }
                let (load_res, load_replayed, load_has_replayed) = self
                    .run_replay_rpc(
                        "session/load",
                        load_params,
                        spec.timeout,
                        spec.expected_gen,
                        spec.buffered_replay,
                    )
                    .await;
                match load_res {
                    Ok(load_reply) => {
                        merge_open_reply_meta(&mut reply, &load_reply);
                        if load_has_replayed {
                            replayed = load_replayed;
                            has_replayed = true;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            sid = %self.id,
                            forked_sid = %resolved_sid,
                            %err,
                            "post-fork session/load replay unavailable; trying fallback"
                        );
                    }
                }
            }

            if !has_replayed && self.agent_id.eq_ignore_ascii_case("codex") {
                let (read_res, read_replayed, read_has_replayed) = self
                    .run_replay_rpc(
                        "_session/read",
                        json!({
                            "sessionId": spec.target_sid,
                            "cwd": spec.cwd,
                        }),
                        spec.timeout,
                        spec.expected_gen,
                        spec.buffered_replay,
                    )
                    .await;
                if read_res.is_ok() && read_has_replayed {
                    replayed = read_replayed;
                    has_replayed = true;
                }
            }

            if !has_replayed && self.agent_id.eq_ignore_ascii_case("codex") {
                let target_sid = spec.target_sid.clone();
                let local_events = tokio::task::spawn_blocking(move || {
                    crate::acp_history_replay::read_codex_session_replay_events(
                        &target_sid,
                        MAX_HISTORY_EVENTS,
                        MAX_TEXT_FIELD_BYTES,
                    )
                })
                .await
                .unwrap_or_default();
                if !local_events.is_empty() {
                    if spec.buffered_replay {
                        replayed = local_events;
                    } else {
                        for ev in local_events {
                            self.emit_event(ev);
                        }
                    }
                    has_replayed = true;
                }
            }

            if !has_replayed && self.is_claude_agent() {
                let target_sid = spec.target_sid.clone();
                let cwd = spec.cwd.to_string();
                let local_events = tokio::task::spawn_blocking(move || {
                    crate::acp_history_replay::read_claude_session_replay_events(
                        &target_sid,
                        &cwd,
                        MAX_HISTORY_EVENTS,
                        MAX_TEXT_FIELD_BYTES,
                    )
                })
                .await
                .unwrap_or_default();
                if !local_events.is_empty() {
                    if spec.buffered_replay {
                        replayed = local_events;
                    } else {
                        for ev in local_events {
                            self.emit_event(ev);
                        }
                    }
                }
            }
        }

        if spec.buffered_replay && !replayed.is_empty() {
            let agent_id = self.agent_id.clone();
            let mut candidate_sids = vec![resolved_sid.clone()];
            if spec.target_sid != resolved_sid {
                candidate_sids.push(spec.target_sid.clone());
            }
            let cwd_owned = spec.cwd.to_string();
            replayed = tokio::task::spawn_blocking(move || {
                crate::acp_history_replay::hydrate_replay_timestamps(
                    &agent_id,
                    &candidate_sids,
                    &cwd_owned,
                    &mut replayed,
                );
                replayed
            })
            .await
            .unwrap_or_default();
        }

        Ok((resolved_sid, reply, replayed))
    }

    pub(in crate::acp) fn initialize_params_for_agent(agent_id: &str) -> Value {
        // Oh My Term is a terminal/session host with no unsaved in-memory IDE
        // buffers. Advertising `fs.readTextFile: true` causes adapters such as
        // `@zed-industries/claude-code-acp` to add the agent's native `Read`
        // tool to `disallowedTools` and route all reads through text-only ACP
        // `fs/read_text_file`, breaking multimodal image/PDF viewing (UTF-8
        // decode error) and reads outside cwd. Keep `reverse_rpc` handlers
        // intact for compatibility, but advertise `false` so agents keep their
        // native file and image tools (matching `terminal: false`).
        let mut capabilities = json!({
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        });
        if agent_id == "codex" {
            // Codex ACP v1 (`@agentclientprotocol/codex-acp` 2.x) supports
            // cursor-based `_session/rewind`, boolean config options, terminal
            // failure tags, native subagent sessions, and AIR `asyncTasks`.
            capabilities["session"] = json!({
                "cursors": {},
                "configOptions": { "boolean": true },
            });
            capabilities["_meta"] = json!({
                "jetbrains": {
                    "air": {
                        "version": 1,
                        "capabilities": [
                            "sessionFailure",
                            "sessionRewind",
                            "nativeSubagentSessions",
                            "asyncTasks"
                        ]
                    }
                },
            });
        } else if agent_id == "claude" {
            // `@agentclientprotocol/claude-agent-acp` v1 supports cursor-based
            // `_session/rewind`, boolean config options (`fast`, `ultracode`),
            // structured `sessionFailure`, live `nativeSubagentSessions`, and
            // `asyncTasks` (`_session/async_task/stop`). Legacy `claude-code-acp`
            // safely ignores these unknown clientCapabilities fields.
            capabilities["session"] = json!({
                "cursors": {},
                "configOptions": { "boolean": true },
            });
            capabilities["_meta"] = json!({
                "jetbrains": {
                    "air": {
                        "version": 1,
                        "capabilities": [
                            "sessionFailure",
                            "sessionRewind",
                            "nativeSubagentSessions",
                            "asyncTasks"
                        ]
                    }
                },
            });
        }
        json!({
            "protocolVersion": 1,
            "clientCapabilities": capabilities,
            "clientInfo": { "name": "oh-my-term", "version": omt_common::version::CLIENT_BUILD },
        })
    }

    pub(in crate::acp) fn initialize_params(&self) -> Value {
        Self::initialize_params_for_agent(&self.agent_id)
    }

    pub(in crate::acp) async fn initialize_and_open_session(
        &self,
        init_timeout: Duration,
        resume_target: Option<(String, bool)>,
        allow_empty_recovery: bool,
    ) -> Result<(), String> {
        self.emit_startup_step("initializing", "Waiting for ACP initialize handshake…");
        let init_res = self
            .send_rpc_request("initialize", self.initialize_params(), Some(init_timeout))
            .await?;

        // Enforce ACP protocol version negotiation (v1)
        let negotiated = init_res
            .get("protocolVersion")
            .or_else(|| init_res.get("protocol_version"))
            .and_then(Value::as_u64);
        if negotiated != Some(1) {
            return Err(format!(
                "unsupported ACP protocolVersion from agent: {:?}",
                negotiated
            ));
        }

        let agent_caps = init_res
            .get("agentCapabilities")
            .or_else(|| init_res.get("agent_capabilities"));
        let (supports_load_session, supports_list_sessions, supports_fork_session) =
            parse_session_capabilities(agent_caps);
        let supports_quota_status = parse_quota_capability(agent_caps);
        let supports_native_subagents = parse_native_subagents_capability(&init_res, agent_caps);
        let prompt_capabilities = parse_prompt_capabilities(&init_res, agent_caps);
        let agent_info = init_res
            .get("agentInfo")
            .or_else(|| init_res.get("agent_info"));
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
            supports_quota_status,
        );

        let current_cwd = self.current_cwd();
        let (cur_gen, has_fork_parent) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.child_gen, st.fork_parent.is_some())
        };
        let open_timeout = session_open_timeout(&self.agent_id, init_timeout, configured_init_timeout());
        let mut missing_history = false;
        let loaded = if let Some((target_sid, do_fork)) = resume_target {
            if !do_fork && !supports_load_session {
                return Err(format!(
                    "{reported_name} does not advertise ACP loadSession support"
                ));
            }
            self.emit_startup_step(
                "opening_session",
                if do_fork {
                    format!("Forking historical session with {reported_name}…")
                } else {
                    format!("Loading historical session with {reported_name}…")
                },
            );
            let result = self
                .open_external_session_rpc(ExternalSessionOpenSpec {
                    target_sid: target_sid.clone(),
                    cwd: &current_cwd,
                    do_fork,
                    supports_load: supports_load_session,
                    supports_fork: supports_fork_session,
                    expected_gen: cur_gen,
                    timeout: open_timeout,
                    buffered_replay: true,
                    claude_meta: self.build_claude_session_meta_from_state(),
                    emit_startup_steps: true,
                    skip_post_fork_replay: has_fork_parent,
                })
                .await;
            match result {
                Ok(opened) => Some(opened),
                Err(err) if !do_fork && self.is_claude_agent() && err == ACP_SESSION_NOT_FOUND => {
                    // A manual history search may contain arbitrary text. Only log valid UUIDs.
                    let requested = (target_sid.len() == 36 && target_sid.bytes().enumerate().all(|(i, b)| {
                        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
                    })).then_some(&target_sid);
                    tracing::warn!(sid = %self.id, target = ?requested, "Claude history not found during initial load");
                    // Never redirect a supplied prompt into a conversation without its context.
                    if !allow_empty_recovery {
                        return Err(format!("{err}; initial prompt not sent"));
                    }
                    missing_history = true;
                    None
                }
                Err(err) => return Err(err),
            }
        } else {
            None
        };
        let unprompted_local = loaded.is_none()
            && matches!(
                omt_common::acp_agents::BuiltinAcpAgent::from_id(&self.agent_id),
                Some(
                    omt_common::acp_agents::BuiltinAcpAgent::Claude
                        | omt_common::acp_agents::BuiltinAcpAgent::Codex
                        | omt_common::acp_agents::BuiltinAcpAgent::Pi
                        | omt_common::acp_agents::BuiltinAcpAgent::Qoder
                )
            );
        let (acp_session_id, new_res) = if let Some((resolved_sid, reply, replayed)) = loaded {
            if !replayed.is_empty() {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                for mut ev in replayed {
                    let ev_ts =
                        crate::acp_history_replay::take_replay_event_wire_ts(&mut ev).unwrap_or(0);
                    st.emit_event_with_ts(ev, ev_ts);
                }
            }
            (resolved_sid, reply)
        } else {
            self.emit_startup_step(
                "opening_session",
                format!("Opening ACP conversation with {reported_name}…"),
            );
            let mut new_params = json!({
                "cwd": current_cwd,
                "mcpServers": [],
            });
            if let Some(meta) = self.build_claude_session_meta_from_state() {
                new_params["_meta"] = meta;
            }
            let new_res = self
                .send_rpc_request("session/new", new_params, Some(open_timeout))
                .await?;

            let acp_session_id = new_res
                .get("sessionId")
                .or_else(|| new_res.get("session_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| "ACP session/new reply missing sessionId".to_string())?
                .to_string();
            (acp_session_id, new_res)
        };

        let (wanted_model, requested_model, observed_model, generation, config_id) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let managed = is_antigravity(&self.agent_id) || self.is_claude_agent()
                || agent_uses_proxy_model_catalog(&self.agent_id)
                || self.agent_id.eq_ignore_ascii_case("codex");
            let wanted = st.provider_id.as_ref().filter(|_| managed)
                .and(st.selected_model_id.as_ref()).cloned();
            let requested = st.requested_model_id.take();
            (
                wanted,
                requested,
                st.child_settings.model.clone(),
                st.child_gen,
                model_config_option_id(st.resuming_config_options.as_ref()).map(str::to_owned),
            )
        };
        if (self.is_claude_agent() || agent_uses_proxy_model_catalog(&self.agent_id))
            && let (Some(wanted), Some(actual)) = (&wanted_model, &observed_model)
            && !acp_model_matches(&self.agent_id, wanted, actual)
        {
            self.apply_model_rpc_with_config(&acp_session_id, generation, wanted, config_id.as_deref())
                .await.map_err(|err| format!("Agent could not apply the provider model '{wanted}': {err}"))?;
        } else if let Some(ref req_model) = requested_model
            && observed_model
                .as_deref()
                .is_none_or(|actual| !acp_model_matches(&self.agent_id, req_model, actual))
            && let Err(err) = self
                .apply_model_rpc_with_config(
                    &acp_session_id,
                    generation,
                    req_model,
                    config_id.as_deref(),
                )
                .await
        {
            tracing::warn!(agent = %self.agent_id, model = %req_model, %err, "could not apply requested default model");
        }

        let mut ready_ev = json!({
            "type": "session_ready",
            "agent_id": self.agent_id,
            "agent_name": reported_name,
            "agent_version": agent_version,
            "acp_session_id": acp_session_id,
            "cwd": current_cwd,
            "modes": viewer_modes(available_native_modes(new_res.get("modes"))),
            "models": new_res.get("models"),
            "prompt_capabilities": prompt_capabilities,
            "capabilities": {
                "attachments": true,
                "queue": true,
                "login_resume": true,
                "subagents": true,
                "sub_term": true,
                "new_session": true,
                "load_session": supports_load_session,
                "list_sessions": supports_list_sessions,
                "fork_session": supports_fork_session,
            },
        });
        if let Some(ref legacy) = legacy_adapter {
            ready_ev["legacy_adapter"] = legacy.clone();
        }

        let startup_downgrade = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.startup_model_target = wanted_model;
            st.check_prompt_model(&self.agent_id)?;
            st.unprompted_local = unprompted_local;
            st.supports_quota_status = supports_quota_status;
            st.supports_native_subagents = supports_native_subagents;
            st.legacy_adapter = legacy_adapter;
            st.record_agent_ready(AgentReady {
                acp_session_id: &acp_session_id,
                supports_load_session,
                supports_list_sessions,
                supports_fork_session,
                prompt_capabilities,
                event: ready_ev,
            }, &self.agent_id)
        };
        if missing_history {
            self.emit_event(json!({
                "type": "system_banner", "level": "warning", "reason": "missing_history",
                "text": "Claude could not find the requested history. This conversation is empty. Choose History to restore another session."
            }));
        }
        if let Some((target_perm, mode_rev, child_gen, maybe_pair)) = startup_downgrade {
            if let Some((cfg_id_opt, mode_id)) = maybe_pair {
                let res = if let Some(cfg_id) = cfg_id_opt {
                    self.send_rpc_request_checked(
                        "session/set_config_option",
                        json!({
                            "sessionId": acp_session_id,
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
                            "sessionId": acp_session_id,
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
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen == child_gen && st.perm_mode_rev == mode_rev {
                            st.finish_permission_sync(&self.agent_id, target_perm);
                        }
                    }
                    Err(err) => {
                        let still_current = {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.child_gen == child_gen && st.perm_mode_rev == mode_rev {
                                st.mode_sync_pending = false;
                                st.mode_downgrade_blocked = true;
                                st.pending_downgrade_mode = Some(target_perm);
                                true
                            } else {
                                false
                            }
                        };
                        if still_current {
                            self.emit_event(json!({
                                "type": "permission_mode_restart_required",
                                "target_mode": target_perm.as_str(),
                                "reason": err,
                            }));
                        }
                    }
                }
            } else {
                self.emit_event(json!({
                    "type": "permission_mode_restart_required",
                    "target_mode": target_perm.as_str(),
                    "reason": format!(
                        "Agent does not advertise a live '{}' permission mode; restart required.",
                        target_perm.as_str()
                    ),
                }));
            }
        }
        let _ = self.persist_to_disk();
        self.notify_catalog();
        Ok(())
    }
}
