use super::*;

impl SessionState {
    pub(in crate::acp) fn emit_permission_mode(&mut self, mode: AcpPermissionMode) {
        self.emit_event(json!({
            "type": "permission_mode_update",
            "permission_mode": mode.as_str(),
            "yolo": mode == AcpPermissionMode::Yolo,
        }));
    }

    pub(in crate::acp) fn record_agent_ready(
        &mut self,
        ready: AgentReady<'_>,
        agent_id: &str,
    ) -> Option<(AcpPermissionMode, u64, u64, Option<NativeMode>)> {
        self.acp_session_id = Some(ready.acp_session_id.to_owned());
        self.supports_load_session = ready.supports_load_session;
        self.supports_list_sessions = ready.supports_list_sessions;
        self.supports_fork_session = ready.supports_fork_session;
        self.prompt_capabilities = ready.prompt_capabilities;
        self.last_activity_ms = now_ms();
        let mut event = ready.event;
        self.latest_config_options = self.resuming_config_options.take();
        self.latest_models = event.get("models").filter(|models| models.is_object()).cloned();
        self.sync_current_model(self.child_settings.model.clone());
        self.sync_current_mode(agent_id);
        event["current_mode"] = json!(self.latest_mode.as_deref().unwrap_or(""));
        event["config_options"] = self.latest_config_options.clone().unwrap_or_else(|| json!([]));
        event["models"] = json!(self.latest_models);
        if let Some(ref synced_name) = self.synced_session_name {
            event["session_name"] = json!(synced_name);
        }
        self.ready_event = Some(event.clone());
        self.native_modes_seen = self.has_native_modes(agent_id);
        self.emit_event(event);
        let target = self.pending_downgrade_mode.unwrap_or(self.permission_mode);
        if self.native_permission_resolves(agent_id, target) {
            if self.mode_sync_pending {
                self.finish_permission_sync(agent_id, target);
            }
            return None;
        }
        let native = self.find_matching_agent_mode(agent_id, target);
        self.mode_sync_pending = native.is_some();
        self.mode_downgrade_blocked = native.is_none();
        self.pending_downgrade_mode = Some(target);
        Some((target, self.perm_mode_rev, self.child_gen, native))
    }

    pub(in crate::acp) fn begin_permission_mode_change(
        &mut self,
        agent_id: &str,
        parsed: AcpPermissionMode,
        auto_edit_safe: impl Fn(&str, &Value) -> bool,
    ) -> PermissionModeChange {
        let prev = self.permission_mode;
        let downgrade = parsed.rank() < prev.rank();
        self.perm_mode_rev = self.perm_mode_rev.saturating_add(1);
        let rev = self.perm_mode_rev;

        let mut auto_list = Vec::new();
        let mut immediate_restart: Option<String> = None;
        let sync_ctx = if !self.sleeping && self.running {
            let target_agent_mode = self.find_matching_agent_mode(agent_id, parsed);
            let agent_has_modes = self.has_native_modes(agent_id);
            if downgrade && self.acp_session_id.is_none() {
                // Still running initial initialize/session/new handshake before
                // the agent's mode table has arrived: enforce locally and defer
                // confirmation to the end of `initialize_and_open_session`.
                self.mode_sync_pending = true;
                self.pending_downgrade_mode = Some(parsed);
                None
            } else if downgrade && target_agent_mode.is_none() && agent_has_modes {
                // Agent advertises its own permission modes, none of which
                // matches the requested downgrade: fail closed and require
                // restart instead of clearing the guard or falsely claiming Ask.
                self.mode_sync_pending = false;
                self.mode_downgrade_blocked = true;
                self.pending_downgrade_mode = Some(parsed);
                immediate_restart = Some(format!(
                    "Agent does not advertise a live '{}' permission mode; restart required.",
                    parsed.as_str()
                ));
                None
            } else if downgrade && target_agent_mode.is_some() {
                // Online downgrade: block new prompts and withhold
                // `permission_mode_update` until the agent confirms the
                // mode RPC so no concurrent prompt can slip through in YOLO.
                self.mode_sync_pending = true;
                self.pending_downgrade_mode = Some(parsed);
                self.acp_session_id
                    .clone()
                    .map(|sid| (sid, self.child_gen, target_agent_mode, self.turn_active))
            } else {
                // Upgrade, same mode, or agent without native mode table
                // (omtc's own permission gate enforces `parsed` immediately).
                self.permission_mode = parsed;
                self.pending_downgrade_mode = None;
                self.mode_downgrade_blocked = false;
                if target_agent_mode.is_none() {
                    self.mode_sync_pending = false;
                }
                self.emit_permission_mode(parsed);
                // Immediately auto-approve eligible waiting permissions when upgrading mode.
                if matches!(
                    parsed,
                    AcpPermissionMode::Yolo | AcpPermissionMode::AutoEdit
                ) {
                    let eligible_ids: Vec<String> = self
                        .pending_permissions
                        .iter()
                        .filter(|(_, p)| {
                            p.allow_once_option.is_some()
                                && (parsed == AcpPermissionMode::Yolo
                                    || auto_edit_safe(&p.tool_kind, &p.raw_tool_call))
                        })
                        .map(|(id, _)| id.clone())
                        .collect();
                    for rid in eligible_ids {
                        if let Some(perm) = self.pending_permissions.remove(&rid)
                            && let Some((oid, oname)) = perm.allow_once_option
                        {
                            auto_list.push((
                                perm.tx,
                                PermissionDecision::Selected {
                                    option_id: oid,
                                    option_name: oname,
                                    auto_mode_rev: Some((parsed, rev)),
                                },
                            ));
                        }
                    }
                }
                self.acp_session_id
                    .clone()
                    .map(|sid| (sid, self.child_gen, target_agent_mode, self.turn_active))
            }
        } else {
            self.mode_sync_pending = true;
            self.pending_downgrade_mode = Some(parsed);
            self.mode_downgrade_blocked = false;
            None
        };
        PermissionModeChange {
            prev_mode: prev,
            is_downgrade: downgrade,
            mode_rev: rev,
            auto_decisions: auto_list,
            agent_mode_sync: sync_ctx,
            immediate_restart_reason: immediate_restart,
        }
    }

    pub(in crate::acp) fn effective_local_mode(&self) -> AcpPermissionMode {
        if let Some(target) = self.pending_downgrade_mode
            && target.rank() < self.permission_mode.rank()
        {
            return target;
        }
        if self.mode_downgrade_blocked {
            return AcpPermissionMode::Ask;
        }
        self.permission_mode
    }

    pub(in crate::acp) fn plan_mode_restore(
        &self,
        agent_id: &str,
        resumed_meta: &Value,
        loading_existing_session: bool,
    ) -> ModeRestorePlan {
        let target = self.pending_downgrade_mode.unwrap_or(self.permission_mode);
        let reported_modes = resumed_meta.get("modes");
        let fresh_modes = available_native_modes(reported_modes);
        let legacy_modes = if loading_existing_session && reported_modes.is_none() {
            self.ready_modes().to_vec()
        } else {
            viewer_modes(fresh_modes)
        };
        let already_applied = self.child_settings.permission_id().is_some_and(|mode| {
            if self.pending_downgrade_mode.is_some() {
                native_permission_matches(agent_id, target, mode)
            } else {
                native_permission_within(agent_id, target, mode)
            }
        });
        let native = if already_applied {
            None
        } else {
            Self::matching_native_mode(
                agent_id,
                target,
                &legacy_modes,
                self.resume_config_options(loading_existing_session),
            )
        };
        ModeRestorePlan {
            revision: self.perm_mode_rev,
            target,
            loading_existing_session,
            legacy_modes,
            native,
        }
    }

    pub(in crate::acp) fn resume_config_options(&self, loading_existing_session: bool) -> Option<&Value> {
        self.resuming_config_options.as_ref().or_else(|| {
            self.latest_config_options
                .as_ref()
                .filter(|_| loading_existing_session)
        })
    }

    pub(in crate::acp) fn native_permission_resolves(&self, agent_id: &str, target: AcpPermissionMode) -> bool {
        target == AcpPermissionMode::Yolo
            || match &self.child_settings.permission {
                NativePermission::Unreported => !self.has_native_modes(agent_id),
                NativePermission::Unknown => false,
                NativePermission::Current(mode) => native_permission_within(agent_id, target, mode),
            }
    }

    pub(in crate::acp) fn finish_permission_sync(&mut self, agent_id: &str, target: AcpPermissionMode) -> bool {
        self.mode_sync_pending = false;
        if !self.native_permission_resolves(agent_id, target) {
            self.mode_downgrade_blocked = true;
            self.pending_downgrade_mode = Some(target);
            self.emit_event(json!({
                "type": "permission_mode_restart_required",
                "target_mode": target.as_str(),
                "reason": "Agent did not confirm the current permission mode.",
            }));
            return false;
        }
        self.mode_downgrade_blocked = false;
        self.pending_downgrade_mode = None;
        if self.permission_mode != target {
            self.permission_mode = target;
            self.emit_permission_mode(target);
        }
        true
    }

    pub(in crate::acp) fn prompt_permission_blocked(&self, agent_id: &str) -> bool {
        self.mode_downgrade_blocked
            || (!self.sleeping
                && (self.mode_sync_pending || !self.native_permission_resolves(agent_id, self.permission_mode)))
    }

    pub(in crate::acp) fn commit_resume_settings(
        &mut self,
        agent_id: &str,
        plan: &ModeRestorePlan,
        resumed_meta: &Value,
    ) -> Result<(), String> {
        if !self.native_permission_resolves(agent_id, plan.target) {
            self.mode_downgrade_blocked = true;
            self.pending_downgrade_mode = Some(plan.target);
            return Err(format!(
                "Agent did not confirm permission mode '{}'",
                plan.target.as_str()
            ));
        }
        if self.permission_mode != plan.target {
            self.permission_mode = plan.target;
            self.emit_permission_mode(plan.target);
        }
        self.mode_sync_pending = false;
        self.mode_downgrade_blocked = false;
        self.pending_downgrade_mode = None;
        self.native_modes_seen = self.has_native_modes(agent_id)
            || !matches!(self.child_settings.permission, NativePermission::Unreported);
        if let Some(options) = self.resuming_config_options.take() {
            self.latest_config_options = Some(options);
        } else if !plan.loading_existing_session {
            self.latest_config_options = None;
        }
        if let Some(models) = resumed_meta.get("models") {
            self.latest_models = Some(models.clone());
        } else if !plan.loading_existing_session {
            self.latest_models = None;
        }
        self.sync_current_model(self.child_settings.model.clone());
        self.sync_current_mode(agent_id);
        Ok(())
    }

    // agy reports native Gemini counters even for a routed model. Use the
    // latest upstream request, never the sum of all tool-call requests.
    pub(in crate::acp) fn routed_usage(&mut self) -> Option<Value> {
        let (proxy, token) = self.active_lease.as_ref()?;
        let event = proxy.gemini_usage(token)?;
        self.latest_usage = Some(event.clone());
        Some(event)
    }

    pub(in crate::acp) fn merge_usage_payload(
        &mut self,
        payload: &Value,
        is_turn_delta: bool,
        turn_id: Option<&str>,
    ) -> Option<Value> {
        let nested = payload.get("usage").unwrap_or(payload);
        let pick_u64 = |keys: &[&str]| -> Option<u64> {
            for k in keys {
                if let Some(v) = payload.get(*k).and_then(Value::as_u64) {
                    return Some(v);
                }
                if let Some(v) = nested.get(*k).and_then(Value::as_u64) {
                    return Some(v);
                }
            }
            None
        };
        let used = pick_u64(&["used", "contextUsed", "context_used"]);
        let size = pick_u64(&[
            "size",
            "contextSize",
            "context_size",
            "maxContextTokens",
            "max_context_tokens",
            "contextWindow",
            "context_window",
        ]);
        let total_tokens = pick_u64(&["totalTokens", "total_tokens"]);
        let input_tokens = pick_u64(&[
            "inputTokens",
            "input_tokens",
            "promptTokens",
            "prompt_tokens",
        ]);
        let output_tokens = pick_u64(&[
            "outputTokens",
            "output_tokens",
            "completionTokens",
            "completion_tokens",
        ]);
        let cached_read_tokens = pick_u64(&[
            "cachedReadTokens",
            "cached_read_tokens",
            "cacheReadInputTokens",
            "cache_read_input_tokens",
            "cacheReadTokens",
            "cache_read_tokens",
        ]);
        let cached_write_tokens = pick_u64(&[
            "cachedWriteTokens",
            "cached_write_tokens",
            "cacheCreationInputTokens",
            "cache_creation_input_tokens",
            "cacheWriteTokens",
            "cache_write_tokens",
        ]);
        let thought_tokens = pick_u64(&[
            "thoughtTokens",
            "thought_tokens",
            "reasoningTokens",
            "reasoning_tokens",
        ]);
        let cost = payload
            .get("cost")
            .or_else(|| nested.get("cost"))
            .filter(|v| !v.is_null())
            .cloned();

        let has_any = used.is_some()
            || size.is_some()
            || total_tokens.is_some()
            || input_tokens.is_some()
            || output_tokens.is_some()
            || cached_read_tokens.is_some()
            || cached_write_tokens.is_some()
            || thought_tokens.is_some()
            || cost.is_some();
        if !has_any {
            return None;
        }

        let prev = self.latest_usage.as_ref();
        let prev_u64 =
            |k: &str| -> Option<u64> { prev.and_then(|p| p.get(k)).and_then(Value::as_u64) };
        let merge_opt = |cur: Option<u64>, k: &str| cur.or_else(|| prev_u64(k));

        // Only accumulate cumulative session_* counters once per completed turn so
        // mid-turn usage_update snapshots never double-count or overwrite totals.
        let should_accumulate = is_turn_delta
            && match turn_id {
                Some(tid) => self.last_usage_turn_id.as_deref() != Some(tid),
                None => true,
            };
        let accum_opt = |cur: Option<u64>, k: &str| -> Option<u64> {
            if !should_accumulate {
                return prev_u64(k);
            }
            match (cur, prev_u64(k)) {
                (Some(c), Some(p)) => Some(p.saturating_add(c)),
                (Some(c), None) => Some(c),
                (None, p) => p,
            }
        };

        let computed_total = total_tokens.or_else(|| {
            if input_tokens.is_some()
                || output_tokens.is_some()
                || cached_read_tokens.is_some()
                || cached_write_tokens.is_some()
                || thought_tokens.is_some()
            {
                Some(
                    input_tokens
                        .unwrap_or(0)
                        .saturating_add(output_tokens.unwrap_or(0))
                        .saturating_add(cached_read_tokens.unwrap_or(0))
                        .saturating_add(cached_write_tokens.unwrap_or(0))
                        .saturating_add(thought_tokens.unwrap_or(0)),
                )
            } else {
                None
            }
        });
        // Context window occupancy (`used`) is strictly distinct from per-turn
        // token consumption: a turn delta must never clobber explicit `used`.
        let eff_used = used.or_else(|| prev_u64("used"));
        let eff_size = merge_opt(size, "size");
        let eff_cost = cost.or_else(|| prev.and_then(|p| p.get("cost")).cloned());

        let usage_ev = json!({
            "type": "usage_update",
            "used": eff_used,
            "size": eff_size,
            "total_tokens": merge_opt(computed_total, "total_tokens"),
            "input_tokens": merge_opt(input_tokens, "input_tokens"),
            "output_tokens": merge_opt(output_tokens, "output_tokens"),
            "cached_read_tokens": merge_opt(cached_read_tokens, "cached_read_tokens"),
            "cached_write_tokens": merge_opt(cached_write_tokens, "cached_write_tokens"),
            "thought_tokens": merge_opt(thought_tokens, "thought_tokens"),
            "session_total_tokens": accum_opt(computed_total, "session_total_tokens"),
            "session_input_tokens": accum_opt(input_tokens, "session_input_tokens"),
            "session_output_tokens": accum_opt(output_tokens, "session_output_tokens"),
            "session_cached_read_tokens": accum_opt(cached_read_tokens, "session_cached_read_tokens"),
            "session_cached_write_tokens": accum_opt(cached_write_tokens, "session_cached_write_tokens"),
            "session_thought_tokens": accum_opt(thought_tokens, "session_thought_tokens"),
            "cost": eff_cost,
        });
        if should_accumulate && let Some(tid) = turn_id {
            self.last_usage_turn_id = Some(tid.to_string());
        }
        self.latest_usage = Some(usage_ev.clone());
        Some(usage_ev)
    }

    pub(in crate::acp) fn publish_commands(&mut self, commands: Value) {
        self.latest_commands = Some(commands.clone());
        self.emit_event(json!({"type": "available_commands", "commands": commands}));
    }

    pub(in crate::acp) fn record_session_update(&mut self, child_gen: u64, commands: Option<Value>) -> Option<String> {
        if self.child_gen != child_gen || !self.running {
            return None;
        }
        // session/load 的回复可能晚于新命令列表。恢复成功后才发布列表，旧对话仍忽略。
        if let Some(commands) = commands {
            if self.resuming {
                self.resuming_commands = Some(commands);
            } else if !self.sleeping {
                self.last_activity_ms = now_ms();
                self.publish_commands(commands);
            }
            return None;
        }
        if self.suppress_replay_updates || self.resuming || self.sleeping || self.prompt_dispatch.as_ref().is_some_and(|d| !d.steering) {
            return None;
        }
        self.last_activity_ms = now_ms();
        Some(self.active_turn_id.clone().unwrap_or_default())
    }

    pub(in crate::acp) fn current_cwd(&self) -> String {
        self.cwd.clone()
    }

    pub(in crate::acp) fn set_active_goal(&mut self, goal: Option<AcpGoalState>) {
        self.active_goal = goal;
        self.goal_rev = self.goal_rev.wrapping_add(1);
        self.emit_event(json!({
            "type": "goal_update",
            "goal": self.active_goal,
            "goal_rev": self.goal_rev,
        }));
    }

    pub(in crate::acp) fn ready_modes(&self) -> &[Value] {
        self.ready_event
            .as_ref()
            .and_then(|ready| ready.get("modes"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub(in crate::acp) fn has_native_modes(&self, agent_id: &str) -> bool {
        self.native_modes_seen
            || has_permission_config(agent_id, self.latest_config_options.as_ref())
            || (!agent_mode_is_work_mode(agent_id)
                && (!self.ready_modes().is_empty()
                    || self.latest_mode.as_ref().is_some_and(|mode| !mode.is_empty())))
    }

    pub(in crate::acp) fn find_matching_agent_mode(&self, agent_id: &str, perm_mode: AcpPermissionMode) -> Option<NativeMode> {
        Self::matching_native_mode(
            agent_id,
            perm_mode,
            self.ready_modes(),
            self.latest_config_options.as_ref(),
        )
    }

    pub(in crate::acp) fn matching_native_mode(
        agent_id: &str,
        perm_mode: AcpPermissionMode,
        legacy_modes: &[Value],
        config_options: Option<&Value>,
    ) -> Option<NativeMode> {
        if let Some(arr) = config_options.and_then(Value::as_array) {
            for opt in arr {
                if !is_permission_mode_config(agent_id, opt) {
                    continue;
                }
                let cfg_id = opt.get("id").and_then(Value::as_str).unwrap_or("mode");
                if let Some(options) = opt.get("options").and_then(Value::as_array) {
                    for item in options {
                        let val = item
                            .get("value")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if native_permission_matches(agent_id, perm_mode, val) {
                            return Some((Some(cfg_id.to_string()), val.to_string()));
                        }
                    }
                }
            }
        }
        for mode in legacy_modes {
            let id = mode.get("id").and_then(Value::as_str).unwrap_or("");
            if !agent_mode_is_work_mode(agent_id) && native_permission_matches(agent_id, perm_mode, id) {
                return Some((None, id.to_string()));
            }
        }
        None
    }

    pub(in crate::acp) fn sync_current_model(&mut self, model: Option<String>) {
        if let Some(Value::Object(models)) = &mut self.latest_models {
            models.remove("current_model_id");
            if let Some(model) = &model {
                models.insert("currentModelId".into(), Value::String(model.clone()));
            } else {
                models.remove("currentModelId");
            }
        }
        if let Some(options) = self.latest_config_options.as_mut().and_then(Value::as_array_mut)
            && let Some(option) = options.iter_mut().find(|option| is_model_config(option))
            && let Some(option) = option.as_object_mut()
        {
            option.remove("current_value");
            if let Some(model) = &model {
                option.insert("currentValue".into(), Value::String(model.clone()));
            } else {
                option.remove("currentValue");
            }
        }
        self.selected_model_id = model;
    }

    pub(in crate::acp) fn sync_current_mode(&mut self, agent_id: &str) {
        self.latest_mode = self.child_settings.mode_id().map(str::to_owned);
        if let Some(options) = self.latest_config_options.as_mut().and_then(Value::as_array_mut) {
            for option in options {
                let mode = if agent_mode_is_work_mode(agent_id) && option["id"] == "mode" {
                    self.child_settings.work_mode.as_deref()
                } else if is_permission_mode_config(agent_id, option) {
                    self.child_settings.permission_id()
                } else {
                    continue;
                };
                if let Some(option) = option.as_object_mut() {
                    option.remove("current_value");
                    if let Some(mode) = mode {
                        option.insert("currentValue".into(), Value::String(mode.to_owned()));
                    } else {
                        option.remove("currentValue");
                    }
                }
            }
        }
    }

    pub(in crate::acp) fn record_agent_settings(
        &mut self,
        agent_id: &str,
        payload: &Value,
        reply: Option<&SettingsReply>,
    ) -> bool {
        let target = self.pending_downgrade_mode.unwrap_or(self.permission_mode);
        let had_conflict = !self.native_permission_resolves(agent_id, target);
        let config_write = match reply {
            Some(SettingsReply::SetConfig { id, .. }) => Some(id.as_str()),
            _ => None,
        };
        let prior_options = self.resume_config_options(self.acp_session_id.is_some());
        let options = acp_config_options(payload).map(|options| {
            let mut options = options.clone();
            for option in options.as_array_mut().into_iter().flatten() {
                if option["category"].is_null()
                    && let Some(id) = option["id"].as_str()
                    && let Some(category) = config_option(prior_options, id)
                        .and_then(|prior| prior.get("category"))
                        .and_then(Value::as_str)
                {
                    option["category"] = Value::String(category.to_owned());
                }
            }
            options
        });
        let options = options.as_ref();
        let written_permission = config_write.filter(|id| {
            (*id == "mode" && !agent_mode_is_work_mode(agent_id))
                || config_option(prior_options, id).is_some_and(|option| {
                    is_permission_mode_config(agent_id, option)
                })
        });
        let written_model = config_write.filter(|id| acp_is_model_config(id, prior_options));
        let permission_option = options.and_then(|opts| {
            opts.as_array()?.iter().find(|option| {
                is_permission_mode_config(agent_id, option)
                    || written_permission.is_some_and(|id| option["id"] == id)
            })
        });
        let modes = payload.get("modes").unwrap_or(payload);
        let mode_field = modes.get("currentModeId").or_else(|| modes.get("current_mode_id"));
        let legacy_mode = acp_reported_mode(modes).or_else(|| match reply {
            Some(SettingsReply::SetMode { mode, sent_at })
                if mode_field.is_none() && *sent_at == Some((self.perm_mode_rev, self.child_settings.mode_read_rev)) =>
            {
                Some(mode.as_str())
            }
            _ => None,
        });
        let work_mode = if agent_mode_is_work_mode(agent_id) {
            config_option_value(options, "mode").or(legacy_mode)
        } else {
            None
        };
        if let Some(mode) = work_mode {
            self.child_settings.work_mode = Some(truncate_str(mode, 256));
        }
        let permission = if let Some(option) = permission_option {
            Some(native_permission_observation(config_option_current_value(option)))
        } else if written_permission.is_some() {
            Some(NativePermission::Unknown)
        } else if !agent_mode_is_work_mode(agent_id)
            && (mode_field.is_some()
                || legacy_mode.is_some()
                || !available_native_modes(Some(modes)).is_empty())
        {
            Some(native_permission_observation(legacy_mode))
        } else {
            None
        };
        let models = payload.get("models").unwrap_or(payload);
        let model_option = options.and_then(|options| options.as_array()?.iter().find(|option| is_model_config(option)));
        let explicit_model = model_option.is_some()
            || ["currentModelId", "current_model_id", "modelId", "model_id"].iter().any(|key| models.get(*key).is_some());
        let model = if let Some(id) = written_model {
            config_option_value(options, id).filter(|model| !model.trim().is_empty())
        } else if let Some(option) = model_option {
            config_option_current_value(option).filter(|model| !model.trim().is_empty())
        } else {
            acp_current_model_id(models)
                .or_else(|| match reply {
                    Some(SettingsReply::SetModel { model, sent_at })
                        if !explicit_model && *sent_at == Some(self.child_settings.model_read_rev) =>
                    {
                        Some(model.as_str()).filter(|id| !id.is_empty())
                    }
                    _ => None,
                })
        };
        if permission.is_some() || work_mode.is_some() {
            self.child_settings.mode_read_rev = self.child_settings.mode_read_rev.saturating_add(1);
        }
        let model_observed = explicit_model || model.is_some() || written_model.is_some();
        let discovered_native = permission.is_some() && !self.native_modes_seen;
        if let Some(permission) = permission {
            self.native_modes_seen = true;
            self.child_settings.permission = permission;
        }
        if model_observed {
            self.child_settings.model_read_rev = self.child_settings.model_read_rev.saturating_add(1);
            self.child_settings.model = model.map(|id| truncate_str(id, 256));
        }
        if self.resuming || self.acp_session_id.is_none() {
            if let Some(options) = options {
                self.resuming_config_options = Some(options.clone());
            }
            return discovered_native && self.resuming;
        }
        if self.sleeping {
            return false;
        }

        self.last_activity_ms = now_ms();
        let mut changed = discovered_native;
        if self.mode_downgrade_blocked && !self.mode_sync_pending
            && self.pending_downgrade_mode.is_some()
            && self.child_settings.permission_id().is_some_and(|mode| native_permission_matches(agent_id, target, mode))
        {
            changed |= self.finish_permission_sync(agent_id, target);
        }
        if let Some(options) = options {
            self.latest_config_options = Some(options.clone());
            changed = true;
        }
        let old_mode = self.latest_mode.clone();
        self.sync_current_mode(agent_id);
        let mode_changed = old_mode != self.latest_mode;
        if !had_conflict
            && !self.mode_downgrade_blocked
            && !self.native_permission_resolves(agent_id, target)
        {
            self.emit_event(json!({
                "type": "permission_mode_restart_required",
                "target_mode": target.as_str(),
                "reason": "Agent reported a different or unknown permission mode.",
            }));
        }
        let newest_model = self.child_settings.model.clone();
        let explicit_target = match reply {
            Some(SettingsReply::SetModel { model, .. }) => Some(model.as_str()),
            Some(SettingsReply::SetConfig { value, .. }) if written_model.is_some() => value.as_deref(),
            _ => None,
        };
        if self.startup_model_target.is_some()
            && let (Some(target), Some(actual)) = (explicit_target, newest_model.as_deref())
            && acp_model_matches(agent_id, target, actual)
        {
            self.startup_model_target = newest_model.clone();
        }
        let model_changed = model_observed && self.selected_model_id != newest_model;
        if model_observed || (options.is_some() && newest_model.is_some()) {
            self.sync_current_model(newest_model);
        }
        if (options.is_some() || mode_changed || model_changed)
            && let Some(options) = self.latest_config_options.as_ref()
        {
            self.emit_event(json!({"type": "config_update", "config_options": options}));
        }
        if mode_changed {
            self.emit_event(json!({"type": "mode_update", "mode_id": self.latest_mode.as_deref().unwrap_or("")}));
        }
        if model_changed {
            self.emit_event(json!({"type": "model_update", "model_id": self.selected_model_id}));
        }
        changed || model_changed || mode_changed
    }
}
