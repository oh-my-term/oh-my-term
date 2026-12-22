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
            self.background_tasks_gen = self.child_gen;
        }
    }

    pub(in crate::acp) fn has_active_background_tasks(&self) -> bool {
        self.background_tasks_gen == self.child_gen && !self.background_tasks.is_empty()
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
        self.background_tasks_gen = self.child_gen;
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
