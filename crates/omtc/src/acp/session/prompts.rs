use super::*;

fn is_slash_command_prompt(text: &str) -> bool {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    let token = rest.split_whitespace().next().unwrap_or("");
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
}

fn can_auto_merge_prompt(prompt: &QueuedPrompt, active_provider: &Option<String>) -> bool {
    !prompt.delivery_unknown
        && !prompt.continuation
        && prompt.auto_retry_attempt == 0
        && &prompt.provider_id == active_provider
        && !is_slash_command_prompt(&prompt.text)
}

/// If two or more consecutive normal user prompts are waiting at the head of
/// the queue under the active provider (none of them slash commands, retries,
/// continuations, or uncertain-delivery entries, and their combined text fits
/// `MAX_TEXT_FIELD_BYTES`), fold them into a single queued prompt so the agent
/// receives them in one turn instead of running them one by one.
fn merge_leading_waiting_prompts(
    queue: &VecDeque<QueuedPrompt>,
    active_provider: &Option<String>,
    next_queue_id: &AtomicU64,
) -> Option<VecDeque<QueuedPrompt>> {
    let start = queue.iter().position(|prompt| !prompt.delivery_unknown)?;
    let head = queue.get(start)?;
    if !can_auto_merge_prompt(head, active_provider) {
        return None;
    }

    let mut texts: Vec<String> = Vec::new();
    let mut combined_len: usize = 0;
    let mut attachments: Vec<AcpPromptAttachment> = Vec::new();
    let mut merged_req_ids: Vec<String> = Vec::new();
    let goal_rev = head.goal_rev;
    let mut merge_count = 0usize;

    for item in queue.iter().skip(start) {
        if !can_auto_merge_prompt(item, active_provider) {
            break;
        }
        // Do not merge prompts created across different /goal revisions.
        if merge_count > 0 && item.goal_rev != goal_rev {
            break;
        }
        let trimmed = item.text.trim();
        let add_len = if trimmed.is_empty() {
            0
        } else if texts.is_empty() {
            trimmed.len()
        } else {
            2 + trimmed.len() // "\n\n" separator
        };
        if merge_count > 0 && combined_len.saturating_add(add_len) > MAX_TEXT_FIELD_BYTES {
            break;
        }
        if merge_count > 0
            && attachments.len().saturating_add(item.attachments.len()) > MAX_ATTACHMENTS_PER_PROMPT
        {
            break;
        }
        if !trimmed.is_empty() {
            texts.push(trimmed.to_string());
            combined_len = combined_len.saturating_add(add_len);
        }
        attachments.extend(item.attachments.clone());
        if let Some(id) = item.client_req_id.as_ref()
            && !merged_req_ids.contains(id)
        {
            merged_req_ids.push(id.clone());
        }
        for id in &item.merged_client_req_ids {
            if !merged_req_ids.contains(id) {
                merged_req_ids.push(id.clone());
            }
        }
        merge_count += 1;
    }

    if merge_count < 2 {
        return None;
    }

    let mut combined = head.clone();
    combined.queue_id = format!("q-{}", next_queue_id.fetch_add(1, Ordering::Relaxed));
    combined.text = texts.join("\n\n");
    combined.attachments = attachments;
    combined.goal_rev = goal_rev;
    combined.delivery_unknown = false;
    combined.client_req_id = merged_req_ids.first().cloned();
    combined.merged_client_req_ids = merged_req_ids;

    let mut next_queue = VecDeque::with_capacity(queue.len() - merge_count + 1);
    for (idx, item) in queue.iter().enumerate() {
        if idx == start {
            next_queue.push_back(combined.clone());
        } else if idx < start || idx >= start + merge_count {
            next_queue.push_back(item.clone());
        }
    }
    Some(next_queue)
}

impl AcpSession {
    pub(in crate::acp) async fn submit_prompt(
        self: &Arc<Self>,
        text: String,
        attachments: Vec<AcpPromptAttachment>,
        delivery: Option<&str>,
        client_req_id: Option<String>,
    ) {
        // If the user explicitly runs `/rename <title>` or `/name <title>` in chat,
        // release any initial OMT name pin so the agent's resulting title update
        // can sync back to OMT.
        let trimmed_prompt = text.trim();
        let explicit_slash_rename = trimmed_prompt
            .strip_prefix("/rename ")
            .or_else(|| trimmed_prompt.strip_prefix("/name "))
            .is_some_and(|rest| !rest.trim().is_empty());
        if explicit_slash_rename {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.omt_name_pinned = false;
            st.pending_claude_custom_title = None;
        }
        let priority = matches!(
            delivery.map(|d| d.trim().to_ascii_lowercase()).as_deref(),
            Some("interrupt" | "steer" | "now")
        );
        match self.queue_prompt(text, attachments, client_req_id.clone(), priority, false) {
            Ok(Some(target)) => self.steer_or_queue(target),
            Ok(None) => self.drain_next_queued_prompt_with_feedback(true),
            Err(err) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "client_req_id": client_req_id,
                    "message": err,
                }));
            }
        }
    }

    pub(in crate::acp) fn queue_prompt(
        self: &Arc<Self>,
        text: String,
        attachments: Vec<AcpPromptAttachment>,
        client_req_id: Option<String>,
        front: bool,
        continuation: bool,
    ) -> Result<Option<SteerTarget>, String> {
        self.queue_prompt_with_retry(text, attachments, client_req_id, front, continuation, 0)
    }

    fn queue_prompt_with_retry(
        self: &Arc<Self>,
        text: String,
        attachments: Vec<AcpPromptAttachment>,
        client_req_id: Option<String>,
        front: bool,
        continuation: bool,
        auto_retry_attempt: u32,
    ) -> Result<Option<SteerTarget>, String> {
        let queue_id = format!("q-{}", self.next_queue_id.fetch_add(1, Ordering::Relaxed));
        if auto_retry_attempt == 0 {
            let cancelled_retry = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.auto_retry_pending {
                    st.auto_retry_pending = false;
                    st.auto_retry_status = None;
                    st.auto_retry_token = st.auto_retry_token.wrapping_add(1);
                    let ev = json!({
                        "type": "auto_retry_update",
                        "auto_retry_limit": st.auto_retry_limit,
                        "pending": false,
                        "status": Value::Null,
                    });
                    st.emit_event(ev);
                    true
                } else {
                    false
                }
            };
            if cancelled_retry {
                self.auto_retry_cancel.notify_waiters();
            }
        }
        let result = self.commit_queue_mutation(true, |st, queue| {
            if !st.running {
                return Err("Agent session has exited.".into());
            }
            if st.provider_switching {
                return Err("LLM provider switch in progress; wait before sending prompts.".into());
            }
            if let Some(request) = client_req_id.as_deref()
                && (queue.iter().any(|entry| {
                    entry.client_req_id.as_deref() == Some(request)
                        || entry.merged_client_req_ids.iter().any(|id| id == request)
                })
                    || st.history.iter().any(|(event, _)| {
                        event.event["type"] == "user_message" && event.event["client_req_id"] == request
                    }))
            {
                return Ok(None);
            }
            if continuation {
                queue.retain(|entry| !entry.continuation || entry.delivery_unknown);
            }
            if queue.len() >= MAX_QUEUED_PROMPTS {
                return Err("Prompt queue is full; wait for pending messages to finish.".into());
            }
            let prompt = QueuedPrompt {
                delivery_unknown: false,
                continuation,
                auto_retry_attempt,
                goal_rev: Some(st.goal_rev),
                queue_id: queue_id.clone(),
                text,
                attachments,
                created_at_ms: now_ms(),
                provider_id: st.provider_id.clone(),
                provider_bound: true,
                client_req_id,
                merged_client_req_ids: Vec::new(),
            };
            if continuation {
                queue.push_front(prompt);
            } else if front {
                let position = queue.iter().take_while(|item| item.continuation && !item.delivery_unknown).count();
                queue.insert(position, prompt);
            } else {
                queue.push_back(prompt);
            }
            Ok(Some(if front && !continuation { st.steer_target(queue_id) } else { None }))
        })?;
        let Some((target, claim)) = result else { return Ok(None) };
        if let Some((prompt, ctx)) = claim {
            self.run_claimed_prompt(prompt, ctx, None);
        }
        Ok(target)
    }

    pub(in crate::acp) fn drain_next_queued_prompt(self: &Arc<Self>) {
        self.drain_next_queued_prompt_with_feedback(false);
    }

    fn drain_next_queued_prompt_with_feedback(self: &Arc<Self>, emit_block_error: bool) {
        let (claim, block_reason) = {
            let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
            let (merged_record, merged_queue) = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.sleeping {
                    let wake = !st.mode_downgrade_blocked && st.next_waiting_prompt().is_some();
                    drop(st);
                    if wake {
                        self.wake_if_needed();
                    }
                    return;
                }
                if st.next_waiting_prompt().is_none() {
                    return;
                }
                // Check eligibility for draining before folding the queue so we
                // don't mutate a blocked queue prematurely.
                let probe_turn = String::new();
                if st.prioritized.is_none()
                    && st
                        .plan_prompt_claim(&self.agent_id, &st.queued_prompts, probe_turn)
                        .is_some()
                    && let Some(next_queue) = merge_leading_waiting_prompts(
                        &st.queued_prompts,
                        &st.provider_id,
                        &self.next_queue_id,
                    )
                {
                    let record = self.store_dir.as_ref().map(|_| {
                        st.snapshot_record(
                            self.identity(),
                            Some(&next_queue),
                            self.next_persisted_ids(),
                        )
                    });
                    (record, Some(next_queue))
                } else {
                    (None, None)
                }
            };
            if let Some(next_queue) = merged_queue {
                let persisted = match (self.store_dir.as_ref(), merged_record.as_ref()) {
                    (Some(dir), Some(record)) => Self::write_record_to_disk(dir, &self.id, record),
                    _ => Ok(()),
                };
                if persisted.is_ok() {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.replace_queue(next_queue);
                } else if let Err(err) = persisted {
                    tracing::warn!(sid = %self.id, %err, "could not persist auto-merged ACP queue; draining head only");
                }
            }
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.sleeping {
                let wake = !st.mode_downgrade_blocked && st.next_waiting_prompt().is_some();
                drop(st);
                if wake {
                    self.wake_if_needed();
                }
                return;
            }
            if st.next_waiting_prompt().is_none() {
                return;
            }
            let turn_id = format!("t-{}", self.next_turn_id.fetch_add(1, Ordering::Relaxed));
            let claim = st.plan_prompt_claim(&self.agent_id, &st.queued_prompts, turn_id);
            if let Some((prompt, ctx)) = &claim {
                st.claim_prompt(prompt, ctx, false);
                (claim, None)
            } else {
                let reason = if emit_block_error {
                    st.idle_prompt_block_reason(&self.agent_id)
                } else {
                    None
                };
                (None, reason)
            }
        };
        if let Some((prompt, ctx)) = claim {
            self.run_claimed_prompt(prompt, ctx, None);
        } else if let Some(reason) = block_reason {
            self.emit_event(json!({
                "type": "turn_error",
                "message": reason,
            }));
        }
    }

    fn arm_prompt_dispatch(&self, ctx: &ClaimedPrompt, prompt: &QueuedPrompt) -> Result<(), String> {
        let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let record = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.check_prompt_commit(&self.agent_id, ctx, prompt)?;
            if st.prompt_dispatch.as_ref().is_some_and(|dispatch| dispatch.journaled) {
                return Ok(());
            }
            self.store_dir.as_ref().map(|_| {
                let mut record = st.snapshot_record(self.identity(), None, self.next_persisted_ids());
                record.journal_prompt(prompt, &ctx.turn_id);
                record
            })
        };
        if let Some((dir, record)) = self.store_dir.as_ref().zip(record.as_ref()) {
            Self::write_record_to_disk(dir, &self.id, record)?;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dispatch) = st.prompt_dispatch.as_mut() {
            dispatch.journaled = true;
        }
        Ok(())
    }

    async fn send_claimed_prompt(
        &self,
        req: &Value,
        ctx: &ClaimedPrompt,
        prompt: &QueuedPrompt,
        user_message: Value,
    ) -> Result<(), String> {
        let mut frame = JsonLine::new(req)?;
        let mut stdin_guard = tokio::time::timeout(STDIN_WRITE_TIMEOUT, self.stdin.lock())
            .await
            .map_err(|_| "ACP stdin write timed out".to_string())?;
        let stdin = stdin_guard.as_mut()
            .ok_or_else(|| "ACP agent process is no longer running".to_string())?;
        self.arm_prompt_dispatch(ctx, prompt)?;

        let mut user_message = Some(user_message);
        let result = tokio::time::timeout(STDIN_WRITE_TIMEOUT, async {
            loop {
                tokio::select! {
                    biased;
                    result = poll_fn(|cx| {
                        let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if user_message.is_some()
                            && let Err(err) = st.check_prompt_commit(&self.agent_id, ctx, prompt)
                        {
                            return Poll::Ready(Err(err));
                        }
                        let result = frame.poll_write(stdin, cx);
                        if frame.json_complete() && let Some(event) = user_message.take() {
                            // Keep the journal armed until the adapter confirms injection.
                            if req["method"] != "_session/steering" {
                                if prompt.auto_retry_attempt == 0
                                    && supports_fork_edit_agent(&self.agent_id)
                                {
                                    let prev_mode = st.edit_last_message_mode();
                                    if st.fork_edit_user_turns == 0 {
                                        st.fork_edit_prev_point = Some(ForkEditPoint::FreshSession);
                                    } else {
                                        st.fork_edit_prev_point = st
                                            .fork_edit_last_completed_msg_id
                                            .clone()
                                            .map(ForkEditPoint::AtMessage);
                                    }
                                    st.fork_edit_current_turn_msg_id = None;
                                    st.fork_edit_user_turns =
                                        st.fork_edit_user_turns.saturating_add(1);
                                    if st.edit_last_message_mode() != prev_mode {
                                        let cap_ev = st.edit_capability_event();
                                        st.emit_event(cap_ev);
                                    }
                                }
                                st.commit_prompt(prompt, event);
                            }
                        }
                        result
                    }) => if result? { return Ok(()); },
                    _ = self.dispatch_changed.notified() => {}
                }
            }
        }).await.map_err(|_| "ACP stdin write timed out".to_string()).and_then(|result| result);

        let interrupted_frame = result.is_err() && frame.written > 0;
        if interrupted_frame {
            // EOF cannot complete a prefix missing the outer closing brace.
            // A new request needs a separate input stream.
            *stdin_guard = None;
        }
        drop(stdin_guard);

        if result.is_err() {
            let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.claimed_queue_id() == Some(&prompt.queue_id) && st.release_prompt_claim(&ctx.turn_id)
                && !frame.json_complete()
            {
                let update = st.queue_update();
                st.emit_event(update);
            }
            if frame.json_complete() {
                let dispatch = QueuedDispatch { prompt: prompt.clone(), turn_id: ctx.turn_id.clone() };
                st.emit_event(dispatch.uncertain_event());
                st.queued_prompts.retain(|q| q.queue_id != dispatch.prompt.queue_id);
                st.recover_unknown_prompt(dispatch.prompt);
            }
        }
        let persistence = self.persist_to_disk();
        if interrupted_frame {
            self.retire_partial_prompt_child(ctx.child_gen).await;
        }
        if let Err(err) = persistence {
            tracing::warn!(sid = %self.id, %err, "could not persist ACP prompt delivery state");
        }
        result
    }

    async fn retire_partial_prompt_child(&self, child_gen: u64) {
        let _resume = self.resume_lock.lock().await;
        let retirement = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen != child_gen || !st.running || st.sleeping {
                return;
            }
            let can_resume = st.supports_load_session && st.acp_session_id.is_some();
            if can_resume {
                st.child_gen = st.child_gen.saturating_add(1);
                st.sleeping = true;
                st.pid = 0;
                st.agent_state = "sleeping".into();
                st.turn_active = false;
                st.autonomous_turn_active = false;
                st.codex_thread_active = false;
                st.turn_cancelled = false;
                st.active_turn_id = None;
                st.emit_event(json!({"type": "agent_status", "state": "sleeping"}));
                Some((st.child_gen, st.active_lease.take(), std::mem::take(&mut st.pending_permissions)))
            } else {
                None
            }
        };
        let Some((generation, lease, permissions)) = retirement else {
            self.finalize_exited(-1);
            self.terminate_child_process(Some(child_gen)).await;
            return;
        };
        for (_, permission) in permissions {
            let _ = permission.tx.send(PermissionDecision::Cancelled);
        }
        if let Some((proxy, token)) = lease {
            proxy.revoke_token(&token);
        }
        self.terminate_child_process(Some(generation)).await;
    }

    fn steer_or_queue(self: &Arc<Self>, target: SteerTarget) {
        let (prompt, ctx, done) = {
            let _persist = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.turn_active {
                drop(st);
                drop(_persist);
                self.drain_next_queued_prompt_with_feedback(true);
                return;
            }
            if st.turn_cancelled || st.child_gen != target.child_gen
                || st.active_turn_id.as_ref() != Some(&target.turn_id) || st.prompt_dispatch.is_some()
                || st.provider_switching || st.child_settings.pending_write.is_some()
                || st.prompt_permission_blocked(&self.agent_id) || st.check_prompt_model(&self.agent_id).is_err()
            {
                return;
            }
            let Some(prompt) = st.next_waiting_prompt().filter(|p| {
                p.queue_id == target.queue_id && !p.continuation && p.provider_id == st.provider_id
            }).cloned() else { return };
            let Some(acp_sid) = st.acp_session_id.clone() else { return };
            if st.steer_waiters.is_none() || (!is_antigravity(&self.agent_id) && self.agent_id != "qoder"
                && !st.prompt_capabilities.as_ref().is_some_and(|c| c["omtSteering"] == true))
            {
                st.prioritized = Some(target.queue_id);
                let update = st.queue_update();
                st.emit_event(update);
                return;
            }
            let (done, wait) = oneshot::channel();
            let waiters = st.steer_waiters.as_mut().unwrap();
            waiters.retain_mut(|r| matches!(r.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
            waiters.push(wait);
            let ctx = ClaimedPrompt {
                acp_sid,
                turn_id: target.turn_id,
                child_gen: st.child_gen,
                provider_gen: st.provider_gen,
                prompt_capabilities: st.prompt_capabilities.clone(),
            };
            st.prompt_dispatch = Some(PromptDispatch {
                steering: true,
                queue_id: prompt.queue_id.clone(),
                turn_id: ctx.turn_id.clone(),
                journaled: false,
            });
            let update = st.queue_update();
            st.emit_event(update);
            (prompt, ctx, done)
        };
        self.run_claimed_prompt(prompt, ctx, Some(done));
    }

    fn run_claimed_prompt(
        self: &Arc<Self>,
        prompt: QueuedPrompt,
        ctx: ClaimedPrompt,
        steer_done: Option<oneshot::Sender<()>>,
    ) {
        let steering = steer_done.is_some();
        let extension = steering && ctx.prompt_capabilities.as_ref().is_some_and(|c| c["omtSteering"] == true);
        let started_at_ms = now_ms();
        let attach_meta: Vec<Value> = prompt.attachments
            .iter()
            .map(|a| {
                json!({
                    "kind": a.kind,
                    "name": truncate_str(&a.name, 256),
                    "path": a.path.as_deref().map(|p| truncate_str(p, 1024)),
                    "mime_type": a.mime_type.as_deref().map(|m| truncate_str(m, 128)),
                })
            })
            .collect();
        let mut user_message = json!({
            "type": "user_message",
            "turn_id": ctx.turn_id,
            "steering": steering,
            "client_req_id": prompt.client_req_id,
            "goal_rev": prompt.goal_rev,
            "text": truncate_str(&prompt.text, MAX_TEXT_FIELD_BYTES),
            "attachments": attach_meta,
            "created_at_ms": started_at_ms,
        });
        if prompt.auto_retry_attempt > 0 {
            user_message["auto_retry_attempt"] = json!(prompt.auto_retry_attempt);
            if prompt.text == ACP_AUTO_RETRY_CONTINUE_PROMPT {
                user_message["auto_retry_continuation"] = json!(true);
            }
        }
        self.notify_catalog();

        let session = self.clone();
        tokio::spawn(async move {
            let prompt_blocks = build_acp_prompt_blocks(
                &session.id,
                &prompt.text,
                &prompt.attachments,
                ctx.prompt_capabilities.as_ref(),
            );
            let mut params = json!({"sessionId": ctx.acp_sid, "prompt": prompt_blocks});
            let method = if extension {
                params["_meta"] = json!({"steering":{"idleBehavior":"promptRequired"}});
                "_session/steering"
            } else {
                "session/prompt"
            };
            let pending = extension.then(|| user_message.clone());
            let response = session.send_rpc_request_with(
                method, params, extension.then_some(Duration::from_secs(15)), ctx.child_gen,
                async |request| session.send_claimed_prompt(request, &ctx, &prompt, user_message).await,
            ).await;
            if let Some(done) = steer_done {
                {
                    let _persist = session.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen != ctx.child_gen || st.deleted { return; }
                    if let Some(event) = pending {
                        if st.claimed_queue_id() != Some(&prompt.queue_id) { return; }
                        match response.as_ref().ok().and_then(|v| v["outcome"].as_str()) {
                            Some("injected" | "startedNewTurn") => st.commit_prompt(&prompt, event),
                            Some("promptRequired") => {
                                st.release_prompt_claim(&ctx.turn_id);
                                st.prioritized = Some(prompt.queue_id);
                                let update = st.queue_update();
                                st.emit_event(update);
                            }
                            _ => {
                                st.release_prompt_claim(&ctx.turn_id);
                                st.queued_prompts.retain(|q| q.queue_id != prompt.queue_id);
                                st.recover_unknown_prompt(prompt);
                            }
                        }
                    } else if let Err(err) = response {
                        if st.claimed_queue_id() == Some(&prompt.queue_id) {
                            st.release_prompt_claim(&ctx.turn_id);
                        }
                        if !st.queued_prompts.iter().any(|p| p.queue_id == prompt.queue_id) {
                            st.recover_unknown_prompt(prompt);
                            st.emit_event(json!({"type":"system_notice", "text": format!("Could not confirm steering: {err}")}));
                        }
                    }
                }
                let _ = session.persist_to_disk();
                drop(done);
                return;
            }
            // The original request can finish before a concurrent prompt.
            let waiters = {
                let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.child_gen != ctx.child_gen || st.active_turn_id.as_ref() != Some(&ctx.turn_id) { return; }
                st.steer_waiters.take().unwrap_or_default()
            };
            for wait in waiters { let _ = wait.await; }
            let res = response.and_then(|reply| {
                if session.agent_id == "codex"
                    && let Some(error) = codex_prompt_failure(&reply)
                {
                    return Err(error);
                }
                Ok(reply)
            });
            let completed_at_ms = now_ms();
            let duration_ms = completed_at_ms.saturating_sub(started_at_ms);
            // Adapters may hit auth expiry on the first prompt or mid-turn.
            let (auth_issue, auth_had_progress) = res.as_ref().err().map_or((None, false), |err| {
                let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.turn_cancelled
                    || st.child_gen != ctx.child_gen
                    || login::login_command(&session.agent_id).is_none()
                {
                    return (None, false);
                }
                let issue = classify_startup_auth_issue(&session.agent_id, st.provider_id.is_some(), err);
                (issue, st.turn_had_progress(&ctx.turn_id))
            });

            let (leftover, retry_queue, auto_retry_plan) = {
                let _persist = session.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                let was_cancelled = st.turn_cancelled;
                let had_progress = st.turn_had_progress(&ctx.turn_id);
                st.flush_text();
                let inline = if res.is_ok() && !was_cancelled {
                    st.trailing_inline_error(&ctx.turn_id)
                } else {
                    None
                };
                // agy reports executor failures as assistant text followed by end_turn.
                // Keep the failure separate from the decision to retry it.
                let res = match inline.as_deref() {
                    Some(text) if is_antigravity(&session.agent_id)
                        && text.starts_with("⚠ agent executor error:")
                        && text.contains(", Status: ") && text.contains(", Details: ") =>
                    {
                        Err(text.to_owned())
                    }
                    _ => res,
                };
                let inline_transient_err = inline.filter(|text| classify_transient_turn_error(text).is_some());
                let rpc_transient_err = if !was_cancelled && inline_transient_err.is_none() {
                    res.as_ref()
                        .err()
                        .and_then(|err| classify_transient_turn_error(err).map(|_| err.clone()))
                } else {
                    None
                };
                let transient_err = rpc_transient_err.as_ref().or(inline_transient_err.as_ref()).cloned();
                st.release_prompt_claim(&ctx.turn_id);
                let waiting = st.next_waiting_prompt().is_some_and(|head| head.queue_id == prompt.queue_id);
                let retry_queue = !waiting || (res.as_ref().is_err_and(|error| {
                        error == PROMPT_PERMISSION_UNCONFIRMED
                            || error.starts_with("Agent selected model ")
                            || error == "Agent model could not be confirmed before sending"
                            || error == "Agent settings are awaiting confirmation before sending"
                    }) && !st.sleeping && !st.prompt_permission_blocked(&session.agent_id)
                        && st.child_settings.pending_write.is_none()
                        && st.check_prompt_model(&session.agent_id).is_ok());
                let prev_edit_mode = st.edit_last_message_mode();
                if supports_fork_edit_agent(&session.agent_id) && st.child_gen == ctx.child_gen {
                    st.fork_edit_last_completed_msg_id = st.fork_edit_current_turn_msg_id.take();
                }
                let leftover = st.complete_turn(
                    ctx.child_gen, &ctx.turn_id, completed_at_ms, duration_ms, res, auth_issue.is_some(),
                ).unwrap_or_default();
                if st.edit_last_message_mode() != prev_edit_mode {
                    let cap_ev = st.edit_capability_event();
                    st.emit_event(cap_ev);
                }
                let mut auto_retry_plan = None;
                if let Some(err_text) = transient_err
                    && auth_issue.is_none()
                    && !waiting
                    && !was_cancelled
                    && st.running
                    && !st.sleeping
                    && st.child_gen == ctx.child_gen
                {
                    let max_retries = session.effective_max_auto_retries(st.auto_retry_limit);
                    let next_attempt = prompt.auto_retry_attempt.saturating_add(1);
                    let summary = summarize_transient_error(&err_text);
                    let unlimited = max_retries < 0;
                    let allowed = unlimited || (max_retries > 0 && next_attempt <= max_retries as u32);
                    if allowed {
                        let delay = acp_auto_retry_delay(next_attempt);
                        st.auto_retry_token = st.auto_retry_token.wrapping_add(1);
                        st.auto_retry_pending = true;
                        let token = st.auto_retry_token;
                        let (retry_text, retry_attachments) = if inline_transient_err.is_some() || had_progress {
                            (ACP_AUTO_RETRY_CONTINUE_PROMPT.to_string(), Vec::new())
                        } else {
                            (prompt.text.clone(), prompt.attachments.clone())
                        };
                        let progress_label = if unlimited {
                            format!("{next_attempt}/∞")
                        } else {
                            format!("{next_attempt}/{max_retries}")
                        };
                        let status_payload = json!({
                            "attempt": next_attempt,
                            "max_attempts": max_retries,
                            "delay_ms": delay.as_millis() as u64,
                            "retry_at_ms": now_ms().saturating_add(delay.as_millis() as u64),
                            "reason": summary,
                        });
                        st.auto_retry_status = Some(status_payload.clone());
                        let ev = json!({
                            "type": "auto_retry_update",
                            "auto_retry_limit": st.auto_retry_limit,
                            "effective_max_retries": max_retries,
                            "pending": true,
                            "status": status_payload,
                        });
                        st.emit_event(ev);
                        st.emit_event(json!({
                            "type": "system_notice",
                            "auto_retry": true,
                            "attempt": next_attempt,
                            "text": format!(
                                "Transient error ({summary}); automatically retrying in {} ({progress_label})…",
                                format_retry_delay(delay),
                            ),
                        }));
                        auto_retry_plan = Some(AutoRetryPlan {
                            child_gen: ctx.child_gen,
                            token,
                            delay,
                            attempt: next_attempt,
                            text: retry_text,
                            attachments: retry_attachments,
                        });
                    } else if max_retries > 0 {
                        st.auto_retry_status = None;
                        let ev = json!({
                            "type": "auto_retry_update",
                            "auto_retry_limit": st.auto_retry_limit,
                            "effective_max_retries": max_retries,
                            "pending": false,
                            "status": Value::Null,
                        });
                        st.emit_event(ev);
                        st.emit_event(json!({
                            "type": "system_notice",
                            "auto_retry": true,
                            "text": format!(
                                "Auto-retry exhausted ({max_retries}/{max_retries}) after transient error: {summary}"
                            ),
                        }));
                    }
                }
                let should_drain_now = retry_queue && auto_retry_plan.is_none();
                (leftover, should_drain_now, auto_retry_plan)
            };
            for (_, perm) in leftover {
                let _ = perm.tx.send(PermissionDecision::Cancelled);
            }
            let _ = session.persist_to_disk();
            session.notify_catalog();
            session.spawn_refresh_subscription_quota(false);
            let pending_claude_title = {
                let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                st.pending_claude_custom_title
                    .clone()
                    .zip(st.acp_session_id.clone())
            };
            if let Some((title, acp_sid)) = pending_claude_title {
                let sess_for_title = session.clone();
                tokio::spawn(async move {
                    let t_disk = title.clone();
                    let s_disk = acp_sid.clone();
                    let wrote = tokio::task::spawn_blocking(move || {
                        persist_claude_custom_title(&s_disk, &t_disk)
                    })
                    .await
                    .unwrap_or(false);
                    if wrote {
                        let mut st = sess_for_title
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if st.pending_claude_custom_title.as_deref() == Some(title.as_str()) {
                            st.pending_claude_custom_title = None;
                        }
                    }
                });
            }
            if let Some(issue) = auth_issue {
                if session.await_login(issue, ctx.child_gen, Some((ctx.acp_sid, false))).await {
                    if !auth_had_progress {
                        if let Err(err) = session.queue_prompt(prompt.text, prompt.attachments, None, true, false) {
                            session.emit_event(json!({"type":"turn_error","message":err}));
                        }
                    } else {
                        session.set_agent_state("idle");
                    }
                    session.drain_next_queued_prompt();
                }
            } else if let Some(plan) = auto_retry_plan {
                session.spawn_auto_retry(plan);
            } else if retry_queue {
                session.drain_next_queued_prompt();
            }
        });
    }

    pub(in crate::acp) async fn promote_queued_prompt(self: &Arc<Self>, queue_id: &str, resend: bool) {
        let result = self.commit_queue_mutation(false, |st, queue| {
            let Some(position) = queue.iter().position(|prompt| prompt.queue_id == queue_id && prompt.delivery_unknown == resend)
            else {
                return Ok(None);
            };
            let mut prompt = queue.remove(position).expect("queued prompt position");
            prompt.delivery_unknown = false;
            if resend {
                prompt.queue_id = format!("q-{}", self.next_queue_id.fetch_add(1, Ordering::Relaxed));
                queue.push_back(prompt);
            } else {
                let position = queue.iter().take_while(|item| item.continuation && !item.delivery_unknown).count();
                queue.insert(position, prompt);
            }
            Ok(Some(if resend { None } else { st.steer_target(queue_id.to_owned()) }))
        });
        match result {
            Ok(Some((Some(target), _))) => self.steer_or_queue(target),
            Ok(Some((None, _))) => {
                if !resend {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.turn_active {
                        st.prioritized = Some(queue_id.to_owned());
                    }
                }
                self.drain_next_queued_prompt_with_feedback(true);
            }
            Ok(None) if !resend => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.queued_prompts.iter().any(|prompt| prompt.queue_id == queue_id && prompt.delivery_unknown) {
                    st.emit_event(json!({
                        "type": "turn_error",
                        "message": "Delivery is unconfirmed. Use the current client to review and resend this prompt.",
                    }));
                }
            }
            Ok(None) => {}
            Err(err) => {
                self.emit_event(json!({"type": "turn_error", "message": err}));
            }

        }
    }

    pub(in crate::acp) async fn promote_all_queued_prompts(self: &Arc<Self>) {
        let result = self.commit_queue_mutation(false, |st, queue| {
            let mut texts = Vec::new();
            let mut combined_len = 0usize;
            let mut attachments = Vec::new();
            let mut merged_req_ids: Vec<String> = Vec::new();
            let mut kept = VecDeque::new();
            let mut template: Option<QueuedPrompt> = None;
            let mut merged_count = 0usize;
            let mut overflowed = false;
            for item in queue.drain(..) {
                if item.delivery_unknown || overflowed {
                    kept.push_back(item);
                    continue;
                }
                let trimmed = item.text.trim();
                let add_len = if trimmed.is_empty() {
                    0
                } else if texts.is_empty() {
                    trimmed.len()
                } else {
                    2 + trimmed.len()
                };
                if merged_count > 0
                    && (combined_len.saturating_add(add_len) > MAX_TEXT_FIELD_BYTES
                        || attachments.len().saturating_add(item.attachments.len())
                            > MAX_ATTACHMENTS_PER_PROMPT)
                {
                    overflowed = true;
                    kept.push_back(item);
                    continue;
                }
                merged_count += 1;
                if !trimmed.is_empty() {
                    texts.push(trimmed.to_string());
                    combined_len = combined_len.saturating_add(add_len);
                }
                attachments.extend(item.attachments.clone());
                if let Some(id) = item.client_req_id.as_ref()
                    && !merged_req_ids.contains(id)
                {
                    merged_req_ids.push(id.clone());
                }
                for id in &item.merged_client_req_ids {
                    if !merged_req_ids.contains(id) {
                        merged_req_ids.push(id.clone());
                    }
                }
                if template.is_none() {
                    template = Some(item);
                }
            }
            *queue = kept;
            let Some(mut combined) = template else {
                return Ok(None);
            };
            if merged_count == 0 {
                return Ok(None);
            }
            combined.queue_id = format!("q-{}", self.next_queue_id.fetch_add(1, Ordering::Relaxed));
            combined.text = texts.join("\n\n");
            combined.attachments = attachments;
            combined.delivery_unknown = false;
            combined.client_req_id = merged_req_ids.first().cloned();
            combined.merged_client_req_ids = merged_req_ids;
            let pos = queue
                .iter()
                .take_while(|item| item.continuation && !item.delivery_unknown)
                .count();
            let target = st.steer_target(combined.queue_id.clone());
            queue.insert(pos, combined);
            Ok(Some(target))
        });
        match result {
            Ok(Some((Some(target), _))) => self.steer_or_queue(target),
            Ok(Some((None, _))) => self.drain_next_queued_prompt_with_feedback(true),
            Ok(None) => {}
            Err(err) => {
                self.emit_event(json!({"type": "turn_error", "message": err}));
            }
        }
    }

    pub(in crate::acp) async fn handle_edit_last_message(
        self: &Arc<Self>,
        raw_text: String,
        attachments: Vec<AcpPromptAttachment>,
        client_req_id: Option<String>,
        confirm_fork: bool,
    ) {
        let text = raw_text.trim().to_string();
        if text.is_empty() && attachments.is_empty() {
            return;
        }
        enum EditStrategy {
            CursorRewind {
                acp_sid: String,
                child_gen: u64,
                cursor_id: String,
            },
            SlashUndo {
                cmd: &'static str,
            },
            ForkRewind {
                acp_sid: String,
                cwd: String,
                child_gen: u64,
                point: ForkEditPoint,
            },
        }
        let strategy = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running || st.sleeping || st.turn_active || st.provider_switching {
                let message = if st.provider_switching {
                    "LLM provider switch in progress; wait before sending prompts."
                } else {
                    "Stop the current turn before editing the last message."
                };
                drop(st);
                self.emit_event(json!({
                    "type": "turn_error",
                    "client_req_id": client_req_id,
                    "message": message,
                }));
                return;
            }
            if let (Some(acp_sid), Some(cursor_id)) =
                (st.acp_session_id.clone(), st.last_rewind_cursor_id.clone())
            {
                Some(EditStrategy::CursorRewind {
                    acp_sid,
                    child_gen: st.child_gen,
                    cursor_id,
                })
            } else if st.has_command("undo") {
                Some(EditStrategy::SlashUndo { cmd: "/undo" })
            } else if st.has_command("rewind") {
                Some(EditStrategy::SlashUndo { cmd: "/rewind" })
            } else if supports_fork_edit_agent(&self.agent_id)
                && st.can_fork_edit_last_message()
                && let (Some(acp_sid), Some(point)) =
                    (st.acp_session_id.clone(), st.fork_edit_prev_point.clone())
            {
                Some(EditStrategy::ForkRewind {
                    acp_sid,
                    cwd: st.current_cwd(),
                    child_gen: st.child_gen,
                    point,
                })
            } else {
                None
            }
        };
        let Some(strategy) = strategy else {
            self.emit_event(json!({
                "type": "turn_error",
                "client_req_id": client_req_id,
                "message": "This agent does not support rewinding the previous message.",
            }));
            return;
        };
        match strategy {
            EditStrategy::CursorRewind {
                acp_sid,
                child_gen,
                cursor_id,
            } => {
                let params = json!({ "sessionId": acp_sid, "cursorId": cursor_id });
                match self
                    .send_rpc_request_checked(
                        "_session/rewind",
                        params,
                        Some(RPC_TIMEOUT),
                        child_gen,
                        |_| Ok(()),
                    )
                    .await
                {
                    Ok(reply) => {
                        if reply.get("rewound").and_then(Value::as_bool) == Some(false) {
                            let reason = reply
                                .get("reason")
                                .and_then(Value::as_str)
                                .unwrap_or("rejected");
                            self.emit_event(json!({
                                "type": "turn_error",
                                "client_req_id": client_req_id,
                                "message": format!("Agent could not rewind last message ({reason})."),
                            }));
                            return;
                        }
                        let (rewound_turn_id, cap_ev) = {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.last_rewind_cursor_id = None;
                            let tid = st.truncate_last_user_turn();
                            (tid, st.edit_capability_event())
                        };
                        self.emit_event(json!({
                            "type": "turn_rewound",
                            "turn_id": rewound_turn_id,
                        }));
                        self.emit_event(cap_ev);
                        let _ = self.persist_to_disk();
                        self.submit_prompt(text, attachments, None, client_req_id)
                            .await;
                    }
                    Err(err) => {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "client_req_id": client_req_id,
                            "message": format!("Failed to rewind last message: {err}"),
                        }));
                    }
                }
            }
            EditStrategy::ForkRewind {
                acp_sid,
                cwd,
                child_gen,
                point,
            } => {
                if !confirm_fork {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "client_req_id": client_req_id,
                        "message": "Confirm branching into a new session before editing the previous message.",
                    }));
                    return;
                }
                let _mode_guard = self.mode_lock.lock().await;
                let _resume_guard = self.resume_lock.lock().await;
                let still_valid = {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.running
                        && !st.sleeping
                        && !st.turn_active
                        && !st.provider_switching
                        && st.child_gen == child_gen
                        && st.acp_session_id.as_deref() == Some(acp_sid.as_str())
                        && st.can_fork_edit_last_message()
                        && st.fork_edit_prev_point.as_ref() == Some(&point)
                };
                if !still_valid {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "client_req_id": client_req_id,
                        "message": "Session changed before branching; try editing the last message again.",
                    }));
                    return;
                }
                let (method, params, loaded_existing) = match &point {
                    ForkEditPoint::FreshSession => {
                        let mut p = json!({
                            "cwd": cwd,
                            "mcpServers": [],
                        });
                        if let Some(meta) = self.build_claude_session_meta_from_state() {
                            p["_meta"] = meta;
                        }
                        ("session/new", p, false)
                    }
                    ForkEditPoint::AtMessage(target_msg_id) => {
                        let mut p = json!({
                            "sessionId": acp_sid,
                            "cwd": cwd,
                            "mcpServers": [],
                        });
                        if is_antigravity(&self.agent_id) {
                            p["_meta"] = json!({
                                "jetbrains": {
                                    "air": {
                                        "fork": {
                                            "messageId": target_msg_id,
                                        }
                                    }
                                }
                            });
                        } else if self.is_claude_agent() {
                            let mut meta = self
                                .build_claude_session_meta_from_state()
                                .unwrap_or_else(|| json!({}));
                            if !meta.is_object() {
                                meta = json!({});
                            }
                            let cc = meta
                                .as_object_mut()
                                .unwrap()
                                .entry("claudeCode")
                                .or_insert_with(|| json!({}));
                            if !cc.is_object() {
                                *cc = json!({});
                            }
                            let opts = cc
                                .as_object_mut()
                                .unwrap()
                                .entry("options")
                                .or_insert_with(|| json!({}));
                            if !opts.is_object() {
                                *opts = json!({});
                            }
                            opts.as_object_mut()
                                .unwrap()
                                .insert("resumeSessionAt".into(), Value::String(target_msg_id.clone()));
                            p["_meta"] = meta;
                        }
                        ("session/fork", p, true)
                    }
                };
                match self
                    .send_rpc_request_checked(
                        method,
                        params,
                        Some(Duration::from_secs(45)),
                        child_gen,
                        |_| Ok(()),
                    )
                    .await
                {
                    Ok(reply) => {
                        let Some(new_sid) = reply
                            .get("sessionId")
                            .or_else(|| reply.get("session_id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                        else {
                            self.emit_event(json!({
                                "type": "turn_error",
                                "client_req_id": client_req_id,
                                "message": "Agent did not return a session ID for the branched session.",
                            }));
                            return;
                        };
                        if let Err(err) = self
                            .sync_opened_session_settings(&new_sid, child_gen, &reply, loaded_existing)
                            .await
                        {
                            self.close_acp_session_best_effort(&new_sid, child_gen).await;
                            self.emit_event(json!({
                                "type": "turn_error",
                                "client_req_id": client_req_id,
                                "message": format!("Branched session failed permission/model verification: {err}"),
                            }));
                            return;
                        }
                        if acp_sid != new_sid {
                            self.close_acp_session_best_effort(&acp_sid, child_gen).await;
                        }
                        let (rewound_turn_id, cap_ev) = {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.acp_session_id = Some(new_sid.clone());
                            if let Some(modes_obj) = reply.get("modes")
                                && let Some(cm) = modes_obj
                                    .get("currentModeId")
                                    .or_else(|| modes_obj.get("current_mode_id"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                            {
                                st.latest_mode = Some(cm.to_string());
                            }
                            if let Some(cfg_opts) = reply
                                .get("configOptions")
                                .or_else(|| reply.get("config_options"))
                                .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                            {
                                st.latest_config_options = Some(cfg_opts.clone());
                            }
                            if let Some(models_obj) = reply.get("models") {
                                st.latest_models = Some(models_obj.clone());
                            }
                            let latest_models_snapshot = st.latest_models.clone();
                            let latest_config_snapshot = st.latest_config_options.clone();
                            if let Some(Value::Object(ref mut map)) = st.ready_event {
                                map.insert("acp_session_id".into(), Value::String(new_sid.clone()));
                                if let Some(m) = latest_models_snapshot {
                                    map.insert("models".into(), m);
                                }
                                if let Some(c) = latest_config_snapshot {
                                    map.insert("config_options".into(), c);
                                }
                            }
                            st.fork_edit_prev_point = None;
                            st.fork_edit_current_turn_msg_id = None;
                            st.fork_edit_last_completed_msg_id = match point {
                                ForkEditPoint::AtMessage(id) => Some(id),
                                ForkEditPoint::FreshSession => None,
                            };
                            st.fork_edit_user_turns = st.fork_edit_user_turns.saturating_sub(1);
                            let tid = st.truncate_last_user_turn();
                            (tid, st.edit_capability_event())
                        };
                        self.emit_event(json!({
                            "type": "turn_rewound",
                            "turn_id": rewound_turn_id,
                            "acp_session_id": new_sid,
                            "forked": true,
                        }));
                        self.emit_event(cap_ev);
                        let _ = self.persist_to_disk();
                        self.notify_catalog();
                        drop(_resume_guard);
                        drop(_mode_guard);
                        self.submit_prompt(text, attachments, None, client_req_id)
                            .await;
                    }
                    Err(err) => {
                        self.emit_event(json!({
                            "type": "turn_error",
                            "client_req_id": client_req_id,
                            "message": format!("Failed to branch session for editing: {err}"),
                        }));
                    }
                }
            }
            EditStrategy::SlashUndo { cmd } => {
                if let Err(err) = self.queue_prompt(cmd.to_string(), Vec::new(), None, false, false) {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "client_req_id": client_req_id,
                        "message": err,
                    }));
                    return;
                }
                if let Err(err) =
                    self.queue_prompt(text, attachments, client_req_id.clone(), false, false)
                {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "client_req_id": client_req_id,
                        "message": err,
                    }));
                    return;
                }
                self.drain_next_queued_prompt();
            }
        }
    }

    pub(in crate::acp) fn resolve_permission(&self, request_id: &str, option_id: Option<&str>, cancelled: bool) {
        let decision = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(existing) = st.pending_permissions.get(request_id) else {
                return;
            };
            if cancelled {
                let perm = st.pending_permissions.remove(request_id).unwrap();
                Some((perm, PermissionDecision::Cancelled))
            } else if let Some(wanted) = option_id {
                // Validate BEFORE removing so an invalid option_id cannot consume a valid request!
                let found = existing
                    .valid_option_ids
                    .iter()
                    .find(|(id, _)| id == wanted)
                    .cloned();
                if let Some((oid, oname)) = found {
                    let perm = st.pending_permissions.remove(request_id).unwrap();
                    Some((
                        perm,
                        PermissionDecision::Selected {
                            option_id: oid,
                            option_name: oname,
                            auto_mode_rev: None,
                        },
                    ))
                } else {
                    tracing::warn!(
                        sid = %self.id,
                        request_id,
                        option_id = wanted,
                        "ignoring invalid ACP permission option_id"
                    );
                    None
                }
            } else {
                None
            }
        };
        if let Some((perm, dec)) = decision {
            let _ = perm.tx.send(dec);
        }
    }

    pub(in crate::acp) async fn cancel_turn(self: &Arc<Self>) {
        self.cancel_turn_target(None).await;
    }

    fn spawn_auto_retry(self: &Arc<Self>, plan: AutoRetryPlan) {
        let session = self.clone();
        let cancel = self.auto_retry_cancel.clone();
        let retry_now = self.auto_retry_now.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = cancel.notified() => {
                    return;
                }
                _ = retry_now.notified() => {}
                _ = tokio::time::sleep(plan.delay) => {}
            }
            let should_send = {
                let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.auto_retry_pending
                    && st.auto_retry_token == plan.token
                    && st.running
                    && !st.sleeping
                    && !st.provider_switching
                    && !st.turn_active
                    && st.child_gen == plan.child_gen
                {
                    st.auto_retry_pending = false;
                    st.auto_retry_status = None;
                    let ev = json!({
                        "type": "auto_retry_update",
                        "auto_retry_limit": st.auto_retry_limit,
                        "pending": false,
                        "status": Value::Null,
                    });
                    st.emit_event(ev);
                    true
                } else {
                    false
                }
            };
            if !should_send {
                return;
            }
            if let Err(err) = session.queue_prompt_with_retry(
                plan.text,
                plan.attachments,
                None,
                true,
                true,
                plan.attempt,
            ) {
                tracing::debug!(sid = %session.id, %err, "ACP auto-retry enqueue skipped");
            }
        });
    }

    pub(in crate::acp) async fn cancel_turn_target(self: &Arc<Self>, target: Option<(u64, String)>) {
        let cancelled_pending_retry = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.auto_retry_pending {
                st.auto_retry_pending = false;
                st.auto_retry_status = None;
                st.auto_retry_token = st.auto_retry_token.wrapping_add(1);
                let ev = json!({
                    "type": "auto_retry_update",
                    "auto_retry_limit": st.auto_retry_limit,
                    "pending": false,
                    "status": Value::Null,
                });
                st.emit_event(ev);
                true
            } else {
                false
            }
        };
        if cancelled_pending_retry {
            self.auto_retry_cancel.notify_waiters();
            self.emit_event(json!({
                "type": "system_notice",
                "auto_retry": true,
                "text": "Auto-retry cancelled.",
            }));
        }
        let target = target.or_else(|| {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active_turn_id.clone().map(|turn_id| (st.child_gen, turn_id))
        });
        let Some((expected_gen, turn_id)) = target else {
            // Allow Stop/Cancel to interrupt an autonomous Codex turn (e.g. native Goal runner)
            // when no user-initiated prompt turn is active.
            let autonomous = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.running && !st.sleeping && st.autonomous_turn_active {
                    let pending = std::mem::take(&mut st.pending_permissions);
                    Some((st.child_gen, st.acp_session_id.clone(), pending))
                } else {
                    None
                }
            };
            if let Some((expected_gen, acp_sid, pending)) = autonomous {
                for (_, perm) in pending {
                    let _ = perm.tx.send(PermissionDecision::Cancelled);
                }
                if let Some(acp_sid) = acp_sid {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "method": "session/cancel",
                        "params": { "sessionId": acp_sid },
                    });
                    let _ = self.send_json_line(&payload, Duration::from_millis(500), |st| {
                        if !st.running || st.sleeping || st.child_gen != expected_gen || !st.autonomous_turn_active {
                            return Err("autonomous turn already ended before cancel write".into());
                        }
                        Ok(())
                    }, |_| {}).await;
                }
            }
            return;
        };

        let removal = self.commit_queue_mutation(false, |st, queue| {
            if st.child_gen != expected_gen || st.active_turn_id.as_deref() != Some(&turn_id) {
                return Ok(None);
            }
            if st.prompt_dispatch.as_ref().is_some_and(|d| d.steering) {
                return Ok(None);
            }
            Ok(st.claimed_queue_id()
                .and_then(|queue_id| queue.iter().position(|prompt| prompt.queue_id == queue_id))
                .and_then(|position| queue.remove(position)))
        });
        match removal {
            Ok(Some(_)) => return,
            Err(err) => {
                self.emit_event(json!({
                    "type": "turn_error",
                    "message": format!("failed to persist queue cancellation: {err}"),
                }));
                return;
            }
            Ok(None) => {}
        }
        self.cancel_active_turn(expected_gen, turn_id, None).await;
    }

    pub(in crate::acp) async fn cancel_active_turn(
        self: &Arc<Self>, expected_gen: u64, turn_id: String, queued: Option<&str>,
    ) {
        let (acp_sid, pending) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if queued.is_some_and(|id| !st.can_interrupt_for(id)) || st.child_gen != expected_gen || st.active_turn_id.as_deref() != Some(&turn_id)
                || st.prompt_dispatch.as_ref().is_some_and(|d| !d.steering)
            {
                return;
            }
            st.turn_cancelled = true;
            let pending = if st.has_tool_background_work() {
                let fg_ids: Vec<String> = st
                    .pending_permissions
                    .iter()
                    .filter(|(_, p)| !p.is_background)
                    .map(|(id, _)| id.clone())
                    .collect();
                fg_ids
                    .into_iter()
                    .filter_map(|id| st.pending_permissions.remove(&id).map(|p| (id, p)))
                    .collect()
            } else {
                std::mem::take(&mut st.pending_permissions)
            };
            (st.acp_session_id.clone(), pending)
        };
        for (_, perm) in pending {
            let _ = perm.tx.send(PermissionDecision::Cancelled);
        }
        if let Some(acp_sid) = acp_sid {
            let payload = json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": acp_sid },
            });
            let sent = self.send_json_line(&payload, Duration::from_millis(500), |st| {
                if !st.running || st.sleeping || st.child_gen != expected_gen
                    || st.active_turn_id.as_deref() != Some(&turn_id)
                {
                    return Err("turn already ended before cancel write".into());
                }
                Ok(())
            }, |_| {}).await;
            if let Err(err) = sent && !err.contains("already ended") {
                self.emit_event(json!({
                    "type": "turn_error",
                    "turn_id": turn_id,
                    "message": format!("failed to deliver ACP cancel: {err}"),
                }));
            }
        }
    }
}
