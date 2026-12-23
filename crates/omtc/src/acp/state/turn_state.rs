use super::*;

impl SessionState {
    pub(in crate::acp) fn publish_startup_step(&mut self, step: AcpWireEvent, bytes: Arc<Vec<u8>>) {
        self.latest_startup_step = Some(step.event);
        for entry in &self.subscribers {
            let _ = entry.sub_tx.try_send(bytes.clone());
        }
    }

    pub(in crate::acp) fn complete_turn(
        &mut self,
        active_gen: u64,
        turn_id: &str,
        completed_at_ms: u64,
        duration_ms: u64,
        res: Result<Value, String>,
        awaiting_login: bool,
    ) -> Option<HashMap<String, PendingPermission>> {
        if self.child_gen != active_gen || self.active_turn_id.as_deref() != Some(turn_id) {
            return None;
        }
        self.running_tool_ids.clear();
        self.turn_active = false;
        self.turn_cancelled = false;
        self.active_turn_id = None;
        self.activity_completed_unread = true;
        self.last_activity_ms = completed_at_ms;
        let keep_background = self.has_tool_background_work();
        let leftover_perms = if keep_background {
            let fg_ids: Vec<String> = self
                .pending_permissions
                .iter()
                .filter(|(_, p)| !p.is_background)
                .map(|(id, _)| id.clone())
                .collect();
            fg_ids
                .into_iter()
                .filter_map(|id| self.pending_permissions.remove(&id).map(|p| (id, p)))
                .collect()
        } else {
            std::mem::take(&mut self.pending_permissions)
        };
        match res {
            Ok(val) => {
                let stop_reason = val
                    .get("stopReason")
                    .or_else(|| val.get("stop_reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn")
                    .to_string();
                let usage = self.routed_usage().or_else(|| {
                    let raw = val.get("usage").or_else(|| val.get("_meta")?.get("usage"))?;
                    self.merge_usage_payload(raw, true, Some(turn_id))
                });
                if let Some(usage_ev) = usage {
                    self.emit_event(usage_ev);
                }
                if self.active_turn_goal_rev == self.goal_rev
                    && let Some(marker_status) = self.detect_turn_goal_marker(turn_id)
                    && let Some(ref mut goal) = self.active_goal
                    && goal.status == "active"
                {
                    goal.status = marker_status.to_string();
                    goal.updated_at_ms = completed_at_ms;
                    let updated = goal.clone();
                    self.emit_event(json!({
                        "type": "goal_update",
                        "goal": updated,
                        "goal_rev": self.goal_rev,
                    }));
                }
                self.emit_event(json!({
                    "type": "turn_done",
                    "turn_id": turn_id,
                    "stop_reason": stop_reason,
                    "completed_at_ms": completed_at_ms,
                    "duration_ms": duration_ms,
                }));
            }
            Err(ref err) if err == "__omt_turn_cancelled__" => {
                self.emit_event(json!({
                    "type": "turn_done",
                    "turn_id": turn_id,
                    "stop_reason": "cancelled",
                    "completed_at_ms": completed_at_ms,
                    "duration_ms": duration_ms,
                }));
            }
            Err(_) if awaiting_login => {},
            Err(err) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "turn_id": turn_id,
                    "message": err,
                    "completed_at_ms": completed_at_ms,
                    "duration_ms": duration_ms,
                }));
            }
        }
        let next_state = if !self.running {
            "exited"
        } else if awaiting_login {
            "starting"
        } else if self.sleeping {
            "sleeping"
        } else if !self.pending_permissions.is_empty() {
            "awaiting_permission"
        } else {
            "idle"
        };
        self.agent_state = next_state.to_string();
        self.emit_event(json!({
            "type": "agent_status",
            "state": next_state,
        }));
        Some(leftover_perms)
    }

    pub(in crate::acp) fn turn_had_progress(&self, turn_id: &str) -> bool {
        for (ev, _) in &self.history {
            if ev.event.get("turn_id").and_then(Value::as_str) != Some(turn_id) {
                continue;
            }
            match ev.event.get("type").and_then(Value::as_str) {
                Some("tool_call" | "tool_call_update" | "agent_thought_chunk" | "permission_request") => {
                    return true;
                }
                Some("agent_message_chunk") => {
                    let trimmed = ev
                        .event
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if !trimmed.is_empty() && !trimmed.starts_with('⚠') {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    pub(in crate::acp) fn trailing_inline_error(&self, turn_id: &str) -> Option<String> {
        let mut bubble = String::new();
        for (ev, _) in &self.history {
            let ev_type = ev.event.get("type").and_then(Value::as_str);
            let same_turn = ev.event.get("turn_id").and_then(Value::as_str) == Some(turn_id);
            if ev_type == Some("agent_message_chunk") && same_turn {
                if let Some(chunk) = ev.event.get("text").and_then(Value::as_str) {
                    bubble.push_str(chunk);
                }
            } else if matches!(
                ev_type,
                Some(
                    "user_message"
                        | "agent_thought_chunk"
                        | "tool_call"
                        | "permission_request"
                        | "turn_error"
                        | "system_notice"
                )
            ) {
                bubble.clear();
            }
        }
        let trimmed = bubble.trim();
        // Structured Gemini ErrorInfo can include token counts and a request ID.
        let limit = if trimmed.starts_with("⚠ agent executor error:") { 2048 } else { 600 };
        if trimmed.is_empty() || trimmed.len() > limit {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        let looks_like_inline_error = trimmed.starts_with('⚠')
            || lower.starts_with("error:")
            || lower.starts_with("api error")
            || lower.starts_with("request failed")
            || lower.starts_with("agent executor error:")
            || ((lower.starts_with("http ") || lower.starts_with("http/"))
                && turn_error_http_status(&lower).is_some())
            || lower.starts_with("rate limit")
            || lower.starts_with("overloaded");
        if !looks_like_inline_error {
            return None;
        }
        Some(trimmed.to_string())
    }

    pub(in crate::acp) fn truncate_last_user_turn(&mut self) -> Option<String> {
        let pos = self.history.iter().rposition(|(ev, _)| {
            ev.event.get("type").and_then(Value::as_str) == Some("user_message")
        })?;
        let turn_id = self.history[pos]
            .0
            .event
            .get("turn_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        while self.history.len() > pos {
            if let Some((_, bytes)) = self.history.pop_back() {
                self.history_bytes = self.history_bytes.saturating_sub(bytes);
            }
        }
        turn_id
    }

    fn detect_turn_goal_marker(&self, turn_id: &str) -> Option<&'static str> {
        // Evaluate each contiguous assistant message bubble separately, matching
        // acp_transcript.js: only item-creating events break an assistant bubble;
        // metadata events (usage_update, plan, config_update, tool_call_update on
        // existing tools, etc.) keep surrounding text chunks in one bubble.
        let mut bubble = String::new();
        let mut last_marker = None;
        for (ev, _) in &self.history {
            let ev_type = ev.event.get("type").and_then(Value::as_str);
            let same_turn = ev.event.get("turn_id").and_then(Value::as_str) == Some(turn_id);
            if ev_type == Some("agent_message_chunk") && same_turn {
                if let Some(chunk) = ev.event.get("text").and_then(Value::as_str) {
                    bubble.push_str(chunk);
                }
            } else if !bubble.is_empty()
                && (matches!(
                    ev_type,
                    Some(
                        "user_message"
                            | "agent_thought_chunk"
                            | "tool_call"
                            | "permission_request"
                            | "system_banner"
                            | "system_notice"
                    )
                ) || (ev_type == Some("agent_status")
                    && ev.event.get("state").and_then(Value::as_str) == Some("exited")))
            {
                if let Some(m) = detect_goal_completion_marker(&bubble) {
                    last_marker = Some(m);
                }
                bubble.clear();
            }
        }
        if !bubble.is_empty()
            && let Some(m) = detect_goal_completion_marker(&bubble)
        {
            last_marker = Some(m);
        }
        last_marker
    }

    pub(in crate::acp) fn proxy_catalog_model_error(&self, agent_id: &str, model: &str) -> Option<&'static str> {
        if self.provider_id.is_some() && is_antigravity(agent_id) {
            return Some("Antigravity uses the provider default model. Switch providers to change it.");
        }
        if !agent_uses_proxy_model_catalog(agent_id) || self.provider_id.is_none() {
            return None;
        }
        if !model.starts_with("omt-proxy/") {
            return Some("Switch the LLM provider before selecting a model outside it.");
        }
        if self.sleeping && self.selected_model_id.as_deref() != Some(model) {
            return Some("Wake the agent before changing the selected provider's model.");
        }
        None
    }

    pub(in crate::acp) fn select_model(&mut self, agent_id: &str, model_id: &str) -> ModelTarget {
        if !self.running {
            ModelTarget::Rejected("Agent session has exited.".into())
        } else if self.provider_switching {
            ModelTarget::Rejected(
                "LLM provider switch in progress; wait for it to finish before changing model."
                    .into(),
            )
        } else if let Some(error) = self.proxy_catalog_model_error(agent_id, model_id) {
            ModelTarget::Rejected(error.into())
        } else if self.sleeping {
            self.pending_model_id = Some(model_id.to_owned());
            ModelTarget::UpdatedSleeping
        } else {
            ModelTarget::ApplyLive(self.provider_gen)
        }
    }
}
