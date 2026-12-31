use super::*;

impl SessionState {
    pub(in crate::acp) fn catalog_snapshot(&self, session: SessionIdentity<'_>) -> AcpCatalogSnapshot {
        AcpCatalogSnapshot {
            id: session.id.to_owned(),
            name: self
                .synced_session_name
                .clone()
                .unwrap_or_else(|| session.name.to_owned()),
            agent_id: session.agent_id.to_owned(),
            agent_name: session.agent_name.to_owned(),
            cwd: self.cwd.clone(),
            pid: self.pid,
            running: self.running,
            exit_code: self.exit_code,
            agent_state: self.agent_state.clone(),
            acp_session_id: self.acp_session_id.clone(),
            activity_completed_unread: self.activity_completed_unread,
            keep_alive: self.keep_alive,
            synced_name_rev: self.synced_session_name_rev,
        }
    }

    pub(in crate::acp) fn snapshot_record(
        &self,
        session: SessionIdentity<'_>,
        staged_queue: Option<&VecDeque<QueuedPrompt>>,
        next_ids: PersistedIds,
    ) -> PersistedAcpSession {
        let mut history = Vec::new();
        let mut total_bytes = 0usize;
        for (ev, bytes) in self.history.iter().rev() {
            if history.len() >= MAX_PERSISTED_HISTORY_EVENTS
                || total_bytes + *bytes > MAX_PERSISTED_HISTORY_BYTES
            {
                break;
            }
            total_bytes += *bytes;
            history.push(ev.as_ref().clone());
        }
        history.reverse();
        let queue = staged_queue.unwrap_or(&self.queued_prompts);
        let dispatching_prompt = self.prompt_dispatch.as_ref()
            .filter(|dispatch| dispatch.journaled)
            .and_then(|dispatch| self.prompt_journal(queue, dispatch));
        let (unknown_prompts, queued_prompts) = queue.iter()
            .filter(|prompt| dispatching_prompt.as_ref().is_none_or(|dispatch| {
                dispatch.prompt.queue_id != prompt.queue_id
            }))
            .cloned()
            .partition(|prompt| prompt.delivery_unknown);
        PersistedAcpSession {
            v: 2,
            id: session.id.to_owned(),
            name: self
                .synced_session_name
                .clone()
                .unwrap_or_else(|| session.name.to_owned()),
            agent_id: session.agent_id.to_owned(),
            agent_name: session.agent_name.to_owned(),
            cwd: self.cwd.clone(),
            provider_id: self.provider_id.clone(),
            extra_env: session.extra_env.clone(),
            permission_mode: self.permission_mode.as_str().to_string(),
            mode_sync_pending: self.mode_sync_pending,
            mode_downgrade_blocked: self.mode_downgrade_blocked,
            pending_downgrade_mode: self.pending_downgrade_mode.map(|m| m.as_str().to_string()),
            previous_conversation: self.previous_conversation.clone().filter(|_| dispatching_prompt.is_none()),
            fork_parent: self.fork_parent.clone(),
            unprompted_local: self.unprompted_local && dispatching_prompt.is_none(),
            acp_session_id: self.acp_session_id.clone(),
            supports_load_session: self.supports_load_session,
            supports_list_sessions: self.supports_list_sessions,
            supports_fork_session: self.supports_fork_session,
            active_goal: self.active_goal.clone(),
            goal_rev: self.goal_rev,
            keep_alive: self.keep_alive,
            auto_retry_limit: self.auto_retry_limit,
            omt_name_pinned: self.omt_name_pinned,
            explicitly_killed: self.explicit_kill,
            ready_event: self.ready_event.clone(),
            latest_mode: self.latest_mode.clone(),
            native_modes_seen: self.native_modes_seen,
            latest_config_options: self.latest_config_options.clone(),
            latest_commands: self.latest_commands.clone(),
            latest_plan: self.latest_plan.clone(),
            latest_usage: self.latest_usage.clone(),
            latest_models: self.latest_models.clone(),
            selected_model_id: self.selected_model_id.clone(),
            pending_model_id: self.pending_model_id.clone().or_else(|| self.startup_model_target.clone()),
            history_epoch: self.history_epoch.clone(),
            prompt_capabilities: self.prompt_capabilities.clone(),
            queued_prompts,
            unknown_prompts,
            dispatching_prompt,
            next_seq: self.next_seq,
            next_turn_id: next_ids.next_turn_id,
            next_perm_id: next_ids.next_perm_id,
            next_queue_id: next_ids.next_queue_id,
            history,
        }
    }

    pub(in crate::acp) fn next_waiting_prompt(&self) -> Option<&QueuedPrompt> {
        self.queued_prompts.iter().find(|prompt| !prompt.delivery_unknown)
    }

    fn prompt_journal(&self, queue: &VecDeque<QueuedPrompt>, dispatch: &PromptDispatch) -> Option<QueuedDispatch> {
        let prompt = queue.iter().find(|prompt| prompt.queue_id == dispatch.queue_id)?;
        Some(QueuedDispatch { prompt: prompt.clone(), turn_id: dispatch.turn_id.clone() })
    }

    pub(in crate::acp) fn replace_queue(&mut self, queue: VecDeque<QueuedPrompt>) {
        self.queued_prompts = queue;
        let event = self.queue_update();
        self.emit_event(event);
    }

    pub(in crate::acp) fn plan_prompt_claim(
        &self,
        agent_id: &str,
        queue: &VecDeque<QueuedPrompt>,
        turn_id: String,
    ) -> Option<(QueuedPrompt, ClaimedPrompt)> {
        if !self.running || self.sleeping || matches!(self.agent_state.as_str(), "starting" | "error")
            || self.turn_active || self.prompt_dispatch.is_some() || self.provider_switching
            || self.child_settings.pending_write.is_some() || self.prompt_permission_blocked(agent_id)
            || self.check_prompt_model(agent_id).is_err()
        {
            return None;
        }
        let prompt = queue.iter().find(|prompt| !prompt.delivery_unknown)?.clone();
        let acp_sid = self.acp_session_id.clone()?;
        Some((prompt, ClaimedPrompt {
            acp_sid,
            turn_id,
            child_gen: self.child_gen,
            provider_gen: self.provider_gen,
            prompt_capabilities: self.prompt_capabilities.clone(),
        }))
    }

    pub(in crate::acp) fn idle_prompt_block_reason(&self, agent_id: &str) -> Option<String> {
        if !self.running
            || self.sleeping
            || matches!(self.agent_state.as_str(), "starting" | "error")
            || self.turn_active
            || self.prompt_dispatch.is_some()
            || self.provider_switching
            || self.child_settings.pending_write.is_some()
            || self.next_waiting_prompt().is_none()
        {
            return None;
        }
        if self.prompt_permission_blocked(agent_id) {
            return Some(PROMPT_PERMISSION_UNCONFIRMED.into());
        }
        if let Err(err) = self.check_prompt_model(agent_id) {
            return Some(err);
        }
        if self.acp_session_id.is_none() {
            return Some("ACP session is not initialized yet.".into());
        }
        None
    }

    pub(in crate::acp) fn claim_prompt(&mut self, prompt: &QueuedPrompt, claim: &ClaimedPrompt, journaled: bool) {
        self.prompt_dispatch = Some(PromptDispatch {
            steering: false,
            queue_id: prompt.queue_id.clone(),
            turn_id: claim.turn_id.clone(),
            journaled,
        });
        self.running_tool_ids.clear();
        self.autonomous_turn_active = false;
        self.turn_active = true;
        self.turn_cancelled = false;
        self.steer_waiters = Some(Vec::new());
        self.prioritized = None;
        self.active_turn_id = Some(claim.turn_id.clone());
        self.active_turn_goal_rev = prompt.goal_rev.unwrap_or(self.goal_rev);
        self.activity_completed_unread = false;
        self.last_activity_ms = now_ms();
        self.agent_state = "thinking".into();
        self.emit_event(json!({"type": "agent_status", "state": "thinking"}));
    }

    pub(in crate::acp) fn claimed_queue_id(&self) -> Option<&str> {
        self.prompt_dispatch.as_ref().map(|dispatch| dispatch.queue_id.as_str())
    }

    pub(in crate::acp) fn steer_target(&self, queue_id: String) -> Option<SteerTarget> {
        let (child_gen, turn_id) = self.interrupt_target()?;
        Some(SteerTarget { child_gen, turn_id, queue_id })
    }

    pub(in crate::acp) fn can_interrupt_for(&self, queue_id: &str) -> bool {
        self.turn_active && !self.turn_cancelled && self.active_turn_id.is_some()
            && self.running && !self.sleeping && !self.deleted && !self.provider_switching
            && self.prompt_dispatch.is_none() && self.prioritized.as_deref() == Some(queue_id)
            && self.next_waiting_prompt().is_some_and(|q| {
                q.queue_id == queue_id && !q.continuation && q.provider_id == self.provider_id
            })
    }

    pub(in crate::acp) fn interrupt_target(&self) -> Option<(u64, String)> {
        if self.prompt_dispatch.is_some() {
            return None;
        }
        self.active_turn_id.clone().map(|turn_id| (self.child_gen, turn_id))
    }

    pub(in crate::acp) fn check_prompt_model(&self, agent_id: &str) -> Result<(), String> {
        if self.child_settings.model.is_none() && self.child_settings.model_read_rev != 0 {
            return Err("Agent model could not be confirmed before sending".into());
        }
        if let Some(wanted) = self.startup_model_target.as_deref()
            && !self.child_settings.model.as_deref().is_some_and(|actual| acp_model_matches(agent_id, wanted, actual))
        {
            let actual = self.child_settings.model.as_deref().unwrap_or("unknown");
            return Err(format!("Agent selected model '{actual}' instead of the expected model '{wanted}'"));
        }
        Ok(())
    }

    pub(in crate::acp) fn check_prompt_commit(&self, agent_id: &str, ctx: &ClaimedPrompt, prompt: &QueuedPrompt) -> Result<(), String> {
        if !self.running || self.deleted || self.sleeping || self.turn_cancelled
            || self.provider_switching || self.provider_gen != ctx.provider_gen
            || self.child_gen != ctx.child_gen
            || self.active_turn_id.as_deref() != Some(ctx.turn_id.as_str())
            || self.claimed_queue_id() != Some(prompt.queue_id.as_str())
            || self.next_waiting_prompt().map(|head| &head.queue_id) != Some(&prompt.queue_id)
        {
            return Err("__omt_turn_cancelled__".into());
        }
        if self.provider_id != prompt.provider_id {
            return Err("Queued prompt belongs to another LLM provider".into());
        }
        if self.child_settings.pending_write.is_some() {
            return Err("Agent settings are awaiting confirmation before sending".into());
        }
        if self.prompt_permission_blocked(agent_id) {
            return Err(PROMPT_PERMISSION_UNCONFIRMED.into());
        }
        self.check_prompt_model(agent_id)
    }

    pub(in crate::acp) fn commit_prompt(&mut self, prompt: &QueuedPrompt, user_message: Value) {
        self.previous_conversation = None;
        self.unprompted_local = false;
        self.prompt_dispatch = None;
        self.queued_prompts.retain(|entry| entry.queue_id != prompt.queue_id);
        self.startup_model_target = None;
        self.emit_event(user_message);
        let event = self.queue_update();
        self.emit_event(event);
    }

    pub(in crate::acp) fn release_prompt_claim(&mut self, turn_id: &str) -> bool {
        self.prompt_dispatch.take_if(|dispatch| dispatch.turn_id == turn_id).is_some()
    }

    pub(in crate::acp) fn recover_unknown_prompt(&mut self, mut prompt: QueuedPrompt) {
        if self.deleted || self.explicit_kill {
            return;
        }
        prompt.delivery_unknown = true;
        self.queued_prompts.push_back(prompt);
        let event = self.queue_update();
        self.emit_event(event);
    }
}
