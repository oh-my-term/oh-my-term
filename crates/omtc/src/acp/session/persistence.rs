use super::*;

impl AcpSession {
    pub(crate) fn current_cwd(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_cwd()
    }

    pub(in crate::acp) fn identity(&self) -> SessionIdentity<'_> {
        SessionIdentity {
            id: &self.id,
            name: &self.name,
            agent_id: &self.agent_id,
            agent_name: &self.agent_name,
            extra_env: &self.extra_env,
        }
    }

    pub(in crate::acp) fn next_persisted_ids(&self) -> PersistedIds {
        PersistedIds {
            next_turn_id: self.next_turn_id.load(Ordering::Relaxed),
            next_perm_id: self.next_perm_id.load(Ordering::Relaxed),
            next_queue_id: self.next_queue_id.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn catalog_snapshot(&self) -> AcpCatalogSnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.catalog_snapshot(self.identity())
    }

    pub(in crate::acp) fn write_record_to_disk(
        dir: &Path,
        id: &str,
        record: &PersistedAcpSession,
    ) -> Result<(), String> {
        let prepared = Self::prepare_record(dir, record)?;
        Self::publish_record(dir, id, prepared)
    }

    fn prepare_record(
        dir: &Path,
        record: &PersistedAcpSession,
    ) -> Result<tempfile::NamedTempFile, String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create acp-sessions store dir: {e}"))?;
        let bytes =
            serde_json::to_vec(record).map_err(|e| format!("serialize ACP snapshot: {e}"))?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)
            .map_err(|e| format!("create temp ACP snapshot: {e}"))?;
        {
            use std::io::Write as _;
            tmp.write_all(&bytes)
                .map_err(|e| format!("write temp ACP snapshot: {e}"))?;
            tmp.flush()
                .map_err(|e| format!("flush temp ACP snapshot: {e}"))?;
        }
        tmp.as_file()
            .sync_all()
            .map_err(|e| format!("sync temp ACP snapshot: {e}"))?;
        Ok(tmp)
    }

    fn publish_record(dir: &Path, id: &str, tmp: tempfile::NamedTempFile) -> Result<(), String> {
        tmp.persist(persisted_session_path(dir, id))
            .map_err(|e| format!("persist ACP snapshot: {}", e.error))?;
        #[cfg(unix)]
        {
            let dir_file = std::fs::File::open(dir)
                .map_err(|e| format!("open acp-sessions store dir for sync: {e}"))?;
            dir_file
                .sync_all()
                .map_err(|e| format!("sync acp-sessions store dir: {e}"))?;
        }
        Ok(())
    }

    /// Persist a queue mutation to disk BEFORE mutating in-memory `st.queued_prompts`
    /// or broadcasting `queue_update`, serialized under `persist_lock`.
    /// This guarantees no concurrent viewer or reconnect snapshot can ever observe
    /// an uncommitted queue state, and any disk/dir-sync failure leaves memory untouched.
    pub(in crate::acp) fn commit_queue_mutation<R>(
        &self,
        reserve_now: bool,
        check_and_stage: impl FnOnce(&SessionState, &mut VecDeque<QueuedPrompt>) -> Result<Option<R>, String>,
    ) -> QueueMutationResult<R> {
        let _pguard = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (queue, outcome, record, claim) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.deleted {
                return Ok(None);
            }
            let mut queue = st.queued_prompts.clone();
            let Some(outcome) = check_and_stage(&st, &mut queue)? else {
                return Ok(None);
            };
            if let Some(d) = st.prompt_dispatch.as_ref().filter(|d| d.steering && d.journaled)
                && !queue.iter().any(|q| q.queue_id == d.queue_id)
            {
                return Err("Waiting for agent to confirm insertion".into());
            }
            let claim = if reserve_now && st.next_waiting_prompt().is_none() {
                let turn_id = format!("t-{}", self.next_turn_id.fetch_add(1, Ordering::Relaxed));
                st.plan_prompt_claim(&self.agent_id, &queue, turn_id)
            } else {
                None
            };
            let record = self.store_dir.as_ref().map(|_| {
                let mut record = st.snapshot_record(self.identity(), Some(&queue), self.next_persisted_ids());
                if let Some((prompt, ctx)) = &claim {
                    record.journal_prompt(prompt, &ctx.turn_id);
                }
                record
            });
            (queue, outcome, record, claim)
        };
        if let Some((dir, record)) = self.store_dir.as_ref().zip(record.as_ref()) {
            Self::write_record_to_disk(dir, &self.id, record)?;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.replace_queue(queue);
        let claim = claim.filter(|(_, ctx)| {
            st.running && !st.sleeping && st.child_gen == ctx.child_gen && st.provider_gen == ctx.provider_gen
        });
        if let Some((prompt, ctx)) = &claim {
            st.claim_prompt(prompt, ctx, true);
        }
        self.dispatch_changed.notify_one();
        Ok(Some((outcome, claim)))
    }

    pub(crate) fn persist_to_disk(&self) -> Result<(), String> {
        let Some(ref dir) = self.store_dir else {
            return Ok(());
        };
        // Serialize snapshot capture + temp-file write + fsync + atomic rename per session
        // so concurrent saves can never overwrite a newer permission/history state
        // with an older snapshot, and deletions participate in the same lock.
        let _pguard = self.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let record = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.deleted {
                return Ok(());
            }
            st.snapshot_record(self.identity(), None, self.next_persisted_ids())
        };
        Self::write_record_to_disk(dir, &self.id, &record)
    }

    pub(crate) fn apply_keep_alive(&self, keep_alive: bool) {
        let changed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.keep_alive == keep_alive {
                false
            } else {
                st.keep_alive = keep_alive;
                st.emit_event(json!({
                    "type": "keep_alive_update",
                    "keep_alive": keep_alive,
                }));
                true
            }
        };
        if changed {
            let _ = self.persist_to_disk();
            self.notify_catalog();
        }
    }

    fn current_device_max_auto_retries(&self) -> i32 {
        self.catalog
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .map(|c| read_acp_policy_at(&c.acp_policy_path()).max_auto_retries)
            .unwrap_or(crate::acp_policy::DEFAULT_MAX_AUTO_RETRIES)
    }

    pub(in crate::acp) fn effective_max_auto_retries(&self, session_override: Option<i32>) -> i32 {
        session_override.unwrap_or_else(|| self.current_device_max_auto_retries())
    }

    pub(crate) fn apply_auto_retry_limit(&self, raw_limit: Option<i32>) {
        let validated = match raw_limit {
            None => None,
            Some(v) => match crate::acp_policy::validate_auto_retry_limit(v) {
                Ok(clean) => Some(clean),
                Err(err) => {
                    self.emit_event(json!({
                        "type": "turn_error",
                        "message": err,
                    }));
                    return;
                }
            },
        };
        let effective = self.effective_max_auto_retries(validated);
        let (changed, cancel_waiters) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let changed = st.auto_retry_limit != validated;
            st.auto_retry_limit = validated;
            let cancel_waiters = if effective == 0 && st.auto_retry_pending {
                st.auto_retry_pending = false;
                st.auto_retry_status = None;
                st.auto_retry_token = st.auto_retry_token.wrapping_add(1);
                true
            } else {
                false
            };
            let ev = json!({
                "type": "auto_retry_update",
                "auto_retry_limit": st.auto_retry_limit,
                "effective_max_retries": effective,
                "pending": st.auto_retry_pending,
                "status": st.auto_retry_status,
            });
            st.emit_event(ev);
            (changed, cancel_waiters)
        };
        if cancel_waiters {
            self.auto_retry_cancel.notify_waiters();
        }
        if changed {
            let _ = self.persist_to_disk();
        }
    }

    pub(in crate::acp) fn notify_catalog(&self) {
        if let Some(catalog) = self.catalog.as_ref().and_then(std::sync::Weak::upgrade) {
            catalog.notify_changed();
        }
    }

    pub(in crate::acp) fn set_agent_state(&self, next_state: &str) {
        let changed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.agent_state == next_state {
                false
            } else {
                st.agent_state = next_state.to_string();
                true
            }
        };
        if changed {
            self.emit_event(json!({
                "type": "agent_status",
                "state": next_state,
            }));
            self.notify_catalog();
        }
    }
}
