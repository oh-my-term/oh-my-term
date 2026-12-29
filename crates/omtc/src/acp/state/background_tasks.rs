use super::*;

fn clean_task_id(value: Option<&Value>) -> Option<String> {
    let raw = match value? {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    (!raw.is_empty() && raw.len() <= 256).then_some(raw)
}

/// Explicit, structured background/subagent markers reported by ACP tool calls.
/// Titles and free-form text are deliberately not inspected.
fn explicit_background_tool(update: &Value) -> bool {
    if update
        .get("rawInput")
        .or_else(|| update.get("raw_input"))
        .and_then(Value::as_object)
        .is_some_and(|input| {
            matches!(input.get("run_in_background"), Some(Value::Bool(true)))
                || matches!(input.get("background"), Some(Value::Bool(true)))
        })
    {
        return true;
    }
    update
        .get("rawOutput")
        .or_else(|| update.get("raw_output"))
        .and_then(Value::as_object)
        .is_some_and(|output| {
            [
                "agent_id",
                "agentId",
                "backgroundTaskId",
                "background_task_id",
                "shell_id",
                "task_id",
                "taskId",
            ]
            .iter()
            .any(|key| clean_task_id(output.get(*key)).is_some())
        })
}

impl SessionState {
    pub(in crate::acp) fn check_side_question(&self, sid: &str) -> Result<(), String> {
        if self.acp_session_id.as_deref() != Some(sid)
            || self.provider_switching
            || self.sleeping
            || self.resuming
            || !self.running
            || self.deleted
            || !self
                .latest_commands
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|commands| {
                    commands
                        .iter()
                        .any(|cmd| cmd["name"] == "btw" && cmd["input_hint"] == "omt:side-question")
                })
        {
            return Err("Side questions unavailable in this session".to_owned());
        }
        Ok(())
    }

    pub(in crate::acp) fn begin_side_question(
        &mut self,
        sid: &str,
    ) -> Result<(u64, Option<String>), String> {
        self.check_side_question(sid)?;
        let generation = self.child_gen;
        if self.background_tasks_gen == generation && self.background_tasks.contains("side:btw") {
            return Err("A side question is already in progress".into());
        }
        self.record_background_task(generation, "side", "btw", "started");
        Ok((generation, self.selected_model_id.clone()))
    }

    fn sync_background_tasks_gen(&mut self) {
        if self.background_tasks_gen != self.child_gen {
            self.background_tasks.clear();
            self.active_background_turn_id = None;
            self.claude_tasks.clear();
            self.background_tasks_gen = self.child_gen;
        }
    }

    pub(in crate::acp) fn has_active_background_tasks(&self) -> bool {
        self.background_tasks_gen == self.child_gen && !self.background_tasks.is_empty()
    }

    /// True while non-side-question background work (async subagents, background
    /// bash, generic ACP background tools, or a Claude autonomous continuation
    /// turn) is active on the current child generation.
    pub(in crate::acp) fn has_tool_background_work(&self) -> bool {
        self.background_tasks_gen == self.child_gen
            && self.background_tasks.iter().any(|k| !k.starts_with("side:"))
    }

    pub(in crate::acp) fn permission_scope_for_request(&self, my_gen: u64) -> Option<PermissionScope> {
        if !self.running
            || self.sleeping
            || self.resuming
            || self.deleted
            || self.replaying_history
            || self.suppress_replay_updates
            || self.child_gen != my_gen
        {
            return None;
        }
        if self.turn_active {
            if self.turn_cancelled {
                return None;
            }
            return self
                .active_turn_id
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(|t| PermissionScope::Foreground(t.to_string()));
        }
        if self.has_tool_background_work() {
            let label = self
                .active_background_turn_id
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(|id| format!("background-{id}"))
                .unwrap_or_else(|| "background".to_string());
            return Some(PermissionScope::Background(label));
        }
        None
    }

    pub(in crate::acp) fn permission_scope_still_valid(
        &self,
        my_gen: u64,
        scope: &PermissionScope,
    ) -> bool {
        if !self.running
            || self.sleeping
            || self.resuming
            || self.deleted
            || self.replaying_history
            || self.suppress_replay_updates
            || self.child_gen != my_gen
        {
            return false;
        }
        match scope {
            PermissionScope::Foreground(expected_turn_id) => {
                self.turn_active
                    && !self.turn_cancelled
                    && self.active_turn_id.as_deref() == Some(expected_turn_id.as_str())
            }
            PermissionScope::Background(_) => self.has_tool_background_work(),
        }
    }

    pub(in crate::acp) fn drain_orphaned_background_permissions(&mut self) -> Vec<PendingPermission> {
        if self.has_tool_background_work() {
            return Vec::new();
        }
        let ids: Vec<String> = self
            .pending_permissions
            .iter()
            .filter(|(_, p)| p.is_background)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.pending_permissions.remove(&id))
            .collect()
    }

    #[cfg(test)]
    pub(in crate::acp) fn active_background_task_count(&self) -> usize {
        if self.background_tasks_gen != self.child_gen {
            0
        } else {
            self.background_tasks.len()
        }
    }

    pub(in crate::acp) fn clear_background_tasks(&mut self) {
        self.background_tasks.clear();
        self.active_background_turn_id = None;
        self.autonomous_turn_active = false;
        self.codex_thread_active = false;
        self.running_tool_ids.clear();
        self.subagents.clear();
        if !self.claude_tasks.is_empty() {
            self.claude_tasks.clear();
            self.publish_claude_tasks();
        }
        self.background_tasks_gen = self.child_gen;
    }

    fn publish_claude_tasks(&mut self) {
        let event = json!({"type":"background_tasks", "session_id":self.acp_session_id,
            "tasks":self.claude_tasks});
        self.broadcast_event(AcpWireEvent::new(0, event).encode());
    }

    pub(in crate::acp) fn update_claude_background_turn(
        &mut self,
        generation: u64,
        turn_id: &str,
        state: &str,
    ) -> Vec<PendingPermission> {
        let state_norm = state.trim().to_ascii_lowercase();
        let mapped_state = if state_norm == "ended" { "completed" } else { state_norm.as_str() };
        if !self.record_background_task(generation, "bg_turn", turn_id, mapped_state) {
            return Vec::new();
        }
        let clean = turn_id.trim();
        if matches!(mapped_state, "started" | "running") {
            self.active_background_turn_id = Some(clean.to_string());
            Vec::new()
        } else {
            if self.active_background_turn_id.as_deref() == Some(clean) {
                self.active_background_turn_id = None;
            }
            self.drain_orphaned_background_permissions()
        }
    }

    pub(in crate::acp) fn update_claude_task(
        &mut self,
        generation: u64,
        task: &Value,
        id: &str,
        state: &str,
    ) -> Vec<PendingPermission> {
        if !self.record_background_task(generation, "claude", id, state) {
            return Vec::new();
        }
        let mut row = self.claude_tasks.iter().position(|v| v["id"] == id)
            .and_then(|i| self.claude_tasks.remove(i))
            .unwrap_or_else(|| json!({"id":id, "ts":now_ms()}));
        for key in ["kind", "description", "summary"] {
            if let Some(value) = task[key].as_str() {
                row[key] = json!(truncate_str(value, 1024));
            }
        }
        row["state"] = json!(state);
        if state == "started" {
            if let Some(can_stop) = task.get("can_stop").and_then(Value::as_bool) {
                row["can_stop"] = json!(can_stop);
            } else if row.get("can_stop").is_none() {
                row["can_stop"] = json!(false);
            }
            if let Some(tcid) = clean_task_id(task.get("tool_call_id")) {
                row["tool_call_id"] = json!(tcid);
            } else if row.get("tool_call_id").is_none() {
                row["tool_call_id"] = Value::Null;
            }
            if task.get("native_async").and_then(Value::as_bool) == Some(true) {
                row["native_async"] = json!(true);
            }
        } else {
            row["can_stop"] = false.into();
        }
        self.claude_tasks.push_front(row);
        // The adapter owns task state. Never put transient controls in chat history.
        if self.claude_tasks.len() > 128 {
            let oldest = self.claude_tasks.iter().rposition(|row| row["can_stop"] != true)
                .unwrap_or(self.claude_tasks.len() - 1);
            self.claude_tasks.remove(oldest);
        }
        self.publish_claude_tasks();
        self.drain_orphaned_background_permissions()
    }

    pub(in crate::acp) fn check_stop_task(&self, sid: &str, id: &str) -> Result<(), String> {
        if self.running && !self.deleted && !self.sleeping && !self.resuming && !self.provider_switching
            && self.acp_session_id.as_deref() == Some(sid)
            && self.background_tasks_gen == self.child_gen
            && self.background_tasks.contains(&format!("claude:{id}"))
            && self.claude_tasks.iter().any(|row| row["id"] == id && row["can_stop"] == true)
        {
            return Ok(());
        }
        Err("Task unavailable".into())
    }

    pub(in crate::acp) fn claude_task_is_native_async(&self, id: &str) -> bool {
        self.claude_tasks
            .iter()
            .any(|row| row["id"] == id && row["native_async"] == true)
    }

    pub(in crate::acp) fn note_background_activity(&mut self) {
        self.last_activity_ms = now_ms();
    }

    /// Claude task lifecycle reported by the preload before stream routing.
    /// The namespace keeps Claude task IDs separate from generic tool-call keys.
    pub(in crate::acp) fn record_background_task(
        &mut self,
        child_gen: u64,
        source: &str,
        task_id: &str,
        state: &str,
    ) -> bool {
        if child_gen != self.child_gen
            || !self.running
            || self.sleeping
            || self.resuming
            || self.deleted
        {
            return false;
        }
        let task_id = task_id.trim();
        if task_id.is_empty() || task_id.len() > 256 {
            return false;
        }
        let state = state.trim().to_ascii_lowercase();
        let active = matches!(state.as_str(), "started" | "running");
        let terminal = matches!(
            state.as_str(),
            "completed" | "failed" | "stopped" | "cancelled" | "canceled" | "error" | "killed"
        );
        if !active && !terminal {
            return false;
        }
        self.sync_background_tasks_gen();
        let key = format!("{source}:{task_id}");
        if active {
            self.background_tasks.insert(key);
        } else {
            self.background_tasks.remove(&key);
        }
        self.last_activity_ms = now_ms();
        true
    }

    /// Generic ACP tool-call lifecycle keyed by `toolCallId`. Only explicit
    /// background markers or structured background identities are tracked, and
    /// the key is removed when the tool call reaches a terminal status.
    pub(in crate::acp) fn record_tool_lifecycle(&mut self, child_gen: u64, update: &Value) -> bool {
        if child_gen != self.child_gen
            || !self.running
            || self.sleeping
            || self.resuming
            || self.deleted
        {
            return false;
        }
        let Some(tool_id) = clean_task_id(
            update
                .get("toolCallId")
                .or_else(|| update.get("tool_call_id")),
        ) else {
            return false;
        };
        let key = format!("tool:{tool_id}");
        let status = update
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        self.sync_background_tasks_gen();
        if self.turn_active || self.autonomous_turn_active {
            match status.as_str() {
                "completed" | "failed" | "cancelled" | "canceled" | "error" | "rejected" => {
                    self.running_tool_ids.remove(&tool_id);
                }
                "pending" | "in_progress" => { self.running_tool_ids.insert(tool_id.clone()); }
                "" if update["sessionUpdate"] == "tool_call" || update["session_update"] == "tool_call" => {
                    self.running_tool_ids.insert(tool_id.clone());
                }
                _ => {}
            }
        }
        if matches!(
            status.as_str(),
            "completed" | "failed" | "cancelled" | "canceled" | "error" | "rejected"
        ) {
            if self.background_tasks.remove(&key) {
                self.last_activity_ms = now_ms();
                return true;
            }
            return false;
        }
        if !status.is_empty() && !matches!(status.as_str(), "pending" | "in_progress") {
            return false;
        }
        if !self.background_tasks.contains(&key) && !explicit_background_tool(update) {
            return false;
        }
        self.background_tasks.insert(key);
        self.last_activity_ms = now_ms();
        true
    }

    pub(in crate::acp) fn background_reap_eligible(&self) -> bool {
        !self.resuming
            && !self.turn_active
            && !self.autonomous_turn_active
            && self.supports_load_session
            && self.acp_session_id.is_some()
            && self.queued_prompts.is_empty()
            && self.prompt_dispatch.is_none()
            && self.pending_permissions.is_empty()
            && !self.has_active_background_tasks()
    }

    pub(in crate::acp) fn can_hibernate_for_upgrade(&self) -> bool {
        (self.sleeping || self.agent_state == "idle")
            && !self.keep_alive
            && !self.provider_switching
            && !self.auto_retry_pending
            && (self.sleeping || (!self.mode_sync_pending && self.pending_model_id.is_none()))
            && self.child_settings.pending_write.is_none()
            && !self.replaying_history
            && !self.deleted
            && !self.explicit_kill
            && self.acp_session_id.as_ref().is_some_and(|id| !id.trim().is_empty())
            && !self.cwd.trim().is_empty()
            && self.background_reap_eligible()
    }

    pub(in crate::acp) fn idle_reap_eligible_now(&self, now_ms: u64, idle_ms: u64) -> bool {
        self.running
            && !self.sleeping
            && !self.keep_alive
            && self.background_reap_eligible()
            && now_ms.saturating_sub(self.last_activity_ms) >= idle_ms
    }
}
