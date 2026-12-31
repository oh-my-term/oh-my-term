use super::*;

impl AcpManager {
    pub(crate) fn new(catalog: Option<Arc<dyn SessionIndex>>) -> Self {
        let mgr = Self::new_deferred(catalog);
        mgr.reload_from_disk();
        mgr
    }

    pub(crate) fn new_deferred(catalog: Option<Arc<dyn SessionIndex>>) -> Self {
        let store_dir = catalog.as_ref().map(|c| c.acp_store_dir());
        let policy_path = catalog.as_ref().map(|c| c.acp_policy_path());
        Self {
            inner: StdMutex::new(ManagerInner {
                sessions: HashMap::new(),
                starting: HashSet::new(),
                rehydratable_ids: HashSet::new(),
            }),
            rehydrate_lock: StdMutex::new(()),
            reaper_started: std::sync::atomic::AtomicBool::new(false),
            in_flight: Arc::new(()),
            catalog: catalog.as_ref().map(Arc::downgrade),
            store_dir,
            policy_path,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_store_dir(store_dir: PathBuf) -> Self {
        let mgr = Self {
            store_dir: Some(store_dir),
            ..Self::new_deferred(None)
        };
        mgr.reload_from_disk();
        mgr
    }

    pub(crate) fn reload_from_disk(&self) {
        self.load_persisted_sessions();
        if let Some(cat) = self.catalog.as_ref().and_then(std::sync::Weak::upgrade) {
            let ids = cat.acp_rehydratable_ids();
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.rehydratable_ids = ids
                .into_iter()
                .filter(|id| !inner.sessions.contains_key(id))
                .collect();
        }
    }

    fn load_persisted_sessions(&self) {
        let Some(ref dir) = self.store_dir else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        // Read deleted catalog IDs ONCE instead of re-reading catalog per file.
        let deleted_ids: HashSet<String> = self
            .catalog
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .map(|cat| cat.deleted_session_ids())
            .unwrap_or_default();
        let mut loaded = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let Ok(mut rec) = serde_json::from_slice::<PersistedAcpSession>(&raw) else {
                continue;
            };
            if rec.id.is_empty() || rec.agent_id.is_empty() {
                continue;
            }
            if deleted_ids.contains(&rec.id) {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_file(
                    crate::acp::history_archive::persisted_history_archive_path(dir, &rec.id),
                );
                continue;
            }
            if migrate_legacy_persisted_session(&mut rec) {
                if let Err(err) = AcpSession::write_record_to_disk(dir, &rec.id, &rec) {
                    tracing::warn!(sid = %rec.id, %err, "failed to persist one-time migrated ACP session config");
                } else {
                    tracing::info!(sid = %rec.id, agent = %rec.agent_id, "auto-migrated legacy Claude ACP session config to claude-agent-acp schema");
                }
            }
            if let Some(session) = self.build_sleeping_session_from_persisted(rec) {
                loaded.push(session);
            }
        }
        if !loaded.is_empty() {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for session in loaded {
                inner.sessions.entry(session.id.clone()).or_insert(session);
            }
        }
    }

    fn build_sleeping_session_from_persisted(
        &self,
        rec: PersistedAcpSession,
    ) -> Option<Arc<AcpSession>> {
        // Defer `resolve_agent(&rec.agent_id)` until `ensure_awake()` so startup
        // reload never scans PATH / config registry per persisted session.
        // Never widen sandbox to $HOME when the original working directory is
        // missing/unmounted: keep `rec.cwd` verbatim so history stays viewable
        // and `ensure_awake()` verifies the real directory.
        let (canonical_cwd, cwd_display) = if rec.cwd.trim().is_empty() {
            (None, String::new())
        } else {
            match resolve_cwd(&rec.cwd) {
                Ok(p) => (Some(p.clone()), p.to_string_lossy().into_owned()),
                Err(_) => (None, rec.cwd.clone()),
            }
        };
        #[cfg(unix)]
        let cwd_dir_fd = canonical_cwd
            .as_ref()
            .and_then(|p| open_cwd_dir_fd(p).ok());
        let permission_mode =
            AcpPermissionMode::parse(&rec.permission_mode).unwrap_or(AcpPermissionMode::Ask);
        let mut history = VecDeque::new();
        let mut history_bytes = 0usize;
        let mut history_archive = self.store_dir.as_ref().map(|dir| {
            crate::acp::history_archive::AcpHistoryArchive::open_or_load(
                crate::acp::history_archive::persisted_history_archive_path(dir, &rec.id),
            )
        });
        if let Some(ref mut archive) = history_archive {
            archive.backfill_missing_from(&rec.history);
        }
        let rec_last_seq = rec.history.last().map_or(0, |ev| ev.seq);
        let extra_tail = if rec_last_seq > 0 {
            history_archive
                .as_ref()
                .filter(|archive| archive.last_seq().unwrap_or(0) > rec_last_seq)
                .map(|archive| archive.read_tail_events(rec_last_seq))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let fork_ancestors = self
            .store_dir
            .as_deref()
            .zip(rec.fork_parent.as_ref())
            .map(|(dir, fp)| resolve_fork_ancestors(dir, fp))
            .unwrap_or_default();
        let restored_history = rec
            .history
            .first()
            .zip(rec.history.last())
            .and_then(|(first, last)| {
                (!rec.history_epoch.is_empty()
                    && first.seq > 0
                    && last.seq == rec.next_seq.saturating_sub(1)
                    && rec
                        .history
                        .windows(2)
                        .all(|pair| pair[0].seq.checked_add(1) == Some(pair[1].seq)))
                .then(|| {
                    let own_floor = history_archive
                        .as_ref()
                        .and_then(|archive| archive.floor())
                        .filter(|&seq| seq > 0 && seq <= first.seq)
                        .unwrap_or(first.seq);
                    let floor = fork_ancestors_floor(own_floor, &fork_ancestors);
                    RestoredHistory {
                        epoch: rec.history_epoch.clone(),
                        first: floor,
                        through: last.seq,
                    }
                })
            });
        let mut max_seq = rec.next_seq.saturating_sub(1);
        let mut max_turn_num = rec.next_turn_id.saturating_sub(1);
        let mut max_perm_num = rec.next_perm_id.saturating_sub(1);
        let mut max_queue_num = rec.next_queue_id.saturating_sub(1);
        let mut unresolved_perms: Vec<String> = Vec::new();
        let mut resolved_perms: HashSet<String> = HashSet::new();
        let mut ingest_restored = |ev: Arc<AcpWireEvent>, encoded_len: usize| {
            max_seq = max_seq.max(ev.seq);
            if let Some(tid) = ev.event.get("turn_id").and_then(Value::as_str)
                && let Some(num) = tid.strip_prefix("t-").and_then(|s| s.parse::<u64>().ok())
            {
                max_turn_num = max_turn_num.max(num);
            }
            match ev.event.get("type").and_then(Value::as_str) {
                Some("permission_request") => {
                    if let Some(rid) = ev.event.get("request_id").and_then(Value::as_str) {
                        if let Some(num) = rid
                            .rsplit('-')
                            .next()
                            .and_then(|s| s.parse::<u64>().ok())
                        {
                            max_perm_num = max_perm_num.max(num);
                        }
                        unresolved_perms.push(rid.to_string());
                    }
                }
                Some("permission_resolved") => {
                    if let Some(rid) = ev.event.get("request_id").and_then(Value::as_str) {
                        resolved_perms.insert(rid.to_string());
                    }
                }
                _ => {}
            }
            history_bytes += encoded_len;
            history.push_back((ev, encoded_len));
            while history.len() > MAX_HISTORY_EVENTS || history_bytes > MAX_HISTORY_BYTES {
                if let Some((_, bytes)) = history.pop_front() {
                    history_bytes = history_bytes.saturating_sub(bytes);
                } else {
                    break;
                }
            }
        };
        for ev in rec.history {
            let encoded_len = serde_json::to_vec(&ev).map(|b| b.len()).unwrap_or(0);
            ingest_restored(Arc::new(ev), encoded_len);
        }
        for (ev, encoded_len) in extra_tail {
            ingest_restored(ev, encoded_len);
        }
        let mut next_seq = rec.next_seq.max(max_seq + 1).max(1);
        // Any permission_request whose child died across restart can never be
        // answered — mark it cancelled in restored history so viewers never show
        // a dead approval card or collide with future IDs.
        let ts_now = now_ms();
        for rid in unresolved_perms {
            if resolved_perms.insert(rid.clone()) {
                let ev = AcpWireEvent {
                    v: 1,
                    seq: next_seq,
                    ts: ts_now,
                    event: json!({
                        "type": "permission_resolved",
                        "request_id": rid,
                        "outcome": "cancelled",
                    }),
                };
                next_seq = next_seq.saturating_add(1);
                let encoded = ev.encode();
                let encoded_len = encoded.len();
                if let Some(ref mut archive) = history_archive {
                    archive.append_encoded(ev.seq, &encoded);
                }
                history_bytes += encoded_len;
                history.push_back((Arc::new(ev), encoded_len));
            }
        }
        if let Some(turn) = rec.dispatching_prompt.as_ref()
            .and_then(|dispatch| dispatch.turn_id.strip_prefix("t-"))
            .and_then(|id| id.parse::<u64>().ok())
        {
            max_turn_num = max_turn_num.max(turn);
        }
        let dispatch = rec.dispatching_prompt.filter(|dispatch| {
            !rec.explicitly_killed && !history.iter().any(|(event, _)| {
                event.event["type"] == "user_message" && event.event["turn_id"] == dispatch.turn_id
                    && event.event["client_req_id"].as_str() == dispatch.prompt.client_req_id.as_deref()
            })
        });
        if let Some(dispatch) = &dispatch {
            let ev = AcpWireEvent::new(next_seq, dispatch.uncertain_event());
            next_seq = next_seq.saturating_add(1);
            let encoded = ev.encode();
            let bytes = encoded.len();
            if let Some(ref mut archive) = history_archive {
                archive.append_encoded(ev.seq, &encoded);
            }
            history_bytes += bytes;
            history.push_back((Arc::new(ev), bytes));
        }
        let mut queue_ids = HashSet::new();
        let mut restored_queue = VecDeque::new();
        if !rec.explicitly_killed {
            let entries = dispatch.into_iter().map(|entry| (entry.prompt, true))
                .chain(rec.unknown_prompts.into_iter().map(|prompt| (prompt, true)))
                .chain(rec.queued_prompts.into_iter().map(|prompt| (prompt, false)));
            for (mut prompt, uncertain) in entries {
                if let Some(num) = prompt.queue_id.strip_prefix("q-").and_then(|id| id.parse::<u64>().ok()) {
                    max_queue_num = max_queue_num.max(num);
                }
                if !queue_ids.insert(prompt.queue_id.clone()) {
                    continue;
                }
                if !prompt.provider_bound {
                    prompt.provider_id = rec.provider_id.clone();
                    prompt.provider_bound = true;
                }
                prompt.delivery_unknown |= uncertain;
                restored_queue.push_back(prompt);
            }
        }
        let next_turn_id = rec.next_turn_id.max(max_turn_num.saturating_add(1)).max(1);
        let next_perm_id = rec.next_perm_id.max(max_perm_num.saturating_add(1)).max(1);
        let next_queue_id = rec.next_queue_id.max(max_queue_num.saturating_add(1)).max(1);
        let is_killed = rec.explicitly_killed;
        let agent_name = if !rec.agent_name.is_empty() {
            rec.agent_name
        } else {
            rec.agent_id.clone()
        };
        let perm_epoch = match generate_perm_epoch() {
            Ok(ep) => ep,
            Err(err) => {
                tracing::error!(sid = %rec.id, %err, "CSPRNG failed generating ACP permission epoch");
                return None;
            }
        };
        // Always mint a fresh history_epoch when hydrating from disk: events may have
        // been streamed to viewers after the last flush before a crash/restart, so
        // reusing the persisted epoch could let a viewer skip diverged sequence numbers.
        let history_epoch = match generate_perm_epoch() {
            Ok(ep) => ep,
            Err(err) => {
                tracing::error!(sid = %rec.id, %err, "CSPRNG failed generating ACP history epoch");
                return None;
            }
        };
        let reported_model = current_acp_model(
            rec.latest_models.as_ref(),
            rec.latest_config_options.as_ref(),
        )
        .map(str::to_owned);
        let pending_model_id = rec.pending_model_id.or_else(|| {
            rec.selected_model_id.clone().filter(|_| {
                reported_model.is_some() && rec.selected_model_id != reported_model
            })
        });
        let initial_selected_model = reported_model.or(rec.selected_model_id);
        // Older records counted OpenCode's work selector as permission support.
        let native_modes_seen = if rec.v < 2 && rec.agent_id == "opencode" {
            has_permission_config(&rec.agent_id, rec.latest_config_options.as_ref())
        } else {
            rec.native_modes_seen
        };
        let pinned_restored_name = if rec.omt_name_pinned && !rec.name.trim().is_empty() {
            Some(rec.name.clone())
        } else {
            None
        };
        Some(Arc::new(AcpSession {
            id: rec.id,
            name: rec.name,
            agent_id: rec.agent_id,
            agent_name,
            extra_env: rec.extra_env,
            perm_epoch,
            #[cfg(test)]
            test_descriptor: StdMutex::new(None),
            resume_lock: Arc::new(Mutex::new(())),
            mode_lock: Arc::new(Mutex::new(())),
            login: StdMutex::new(None),
            sub_term: StdMutex::new(None),
            wake_task_active: AtomicBool::new(false),
            persist_lock: StdMutex::new(()),
            dispatch_changed: Notify::new(),
            goal_changed: Notify::new(),
            auto_retry_cancel: Arc::new(Notify::new()),
            auto_retry_now: Arc::new(Notify::new()),
            cwd_canonical: StdMutex::new(canonical_cwd),
            #[cfg(unix)]
            cwd_dir_fd: StdMutex::new(cwd_dir_fd),
            stdin: Arc::new(Mutex::new(None)),
            child: Arc::new(Mutex::new(None)),
            next_rpc_id: AtomicU64::new(1),
            next_turn_id: AtomicU64::new(next_turn_id),
            next_perm_id: AtomicU64::new(next_perm_id),
            next_queue_id: AtomicU64::new(next_queue_id),
            pending_rpc: Arc::new(StdMutex::new(HashMap::new())),
            state: Arc::new(StdMutex::new(SessionState {
                cwd: cwd_display,
                next_seq,
                history_epoch,
                restored_history,
                history,
                history_bytes,
                history_archive,
                fork_parent: rec.fork_parent,
                fork_ancestors,
                ready_event: rec.ready_event,
                latest_plan: rec.latest_plan,
                latest_mode: rec.latest_mode,
                native_modes_seen,
                latest_config_options: rec.latest_config_options,
                latest_commands: rec.latest_commands,
                latest_usage: rec.latest_usage,
                latest_models: rec.latest_models,
                selected_model_id: initial_selected_model,
                pending_model_id,
                provider_id: rec.provider_id,
                prompt_capabilities: rec.prompt_capabilities,
                queued_prompts: restored_queue,
                permission_mode,
                mode_sync_pending: rec.mode_sync_pending || !is_killed,
                mode_downgrade_blocked: rec.mode_downgrade_blocked,
                pending_downgrade_mode: rec
                    .pending_downgrade_mode
                    .as_deref()
                    .and_then(AcpPermissionMode::parse),
                agent_state: if is_killed { "exited".into() } else { "sleeping".into() },
                running: !is_killed,
                explicit_kill: is_killed,
                exit_code: if is_killed { Some(-1) } else { None },
                previous_conversation: rec.previous_conversation,
                unprompted_local: rec.unprompted_local,
                acp_session_id: rec.acp_session_id,
                sleeping: !is_killed,
                exit_emitted: is_killed,
                supports_load_session: rec.supports_load_session,
                supports_list_sessions: rec.supports_list_sessions,
                supports_fork_session: rec.supports_fork_session,
                active_goal: rec.active_goal,
                goal_rev: rec.goal_rev,
                active_turn_goal_rev: rec.goal_rev,
                synced_session_name: pinned_restored_name,
                omt_name_pinned: rec.omt_name_pinned,
                keep_alive: rec.keep_alive,
                auto_retry_limit: rec.auto_retry_limit,
                child_gen: 1,
                last_activity_ms: ts_now,
                ..Default::default()
            })),
            catalog: self.catalog.clone(),
            store_dir: self.store_dir.clone(),
        }))
    }

    /// Rehydrate a legacy pre-5.5.0 ACP catalog row (whose process vanished across
    /// an earlier `omtc` restart before `~/.omt/acp-sessions/` existed) into a live
    /// sleeping/resumable `AcpSession` when a viewer re-opens it.
    /// Uses an in-memory index so normal PTY input frames NEVER touch disk, and
    /// serializes rehydration under `rehydrate_lock` so two concurrent viewers can
    /// never construct duplicate objects or race writes to disk.
    pub(crate) fn try_rehydrate_from_catalog(&self, sid: &str) -> bool {
        let Some(catalog) = self.catalog.as_ref().and_then(std::sync::Weak::upgrade) else {
            return false;
        };
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.sessions.contains_key(sid) {
                return true;
            }
            if !inner.rehydratable_ids.contains(sid) {
                return false;
            }
        }
        let _rguard = self.rehydrate_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.sessions.contains_key(sid) {
                return true;
            }
            if !inner.rehydratable_ids.contains(sid) {
                return false;
            }
        }
        let Some((name, agent_id, cwd, acp_session_id, is_exited)) = catalog.acp_row_metadata(sid)
        else {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.rehydratable_ids.remove(sid);
            return false;
        };
        // Legacy rows missing cwd OR acp_session_id cannot be resumed safely
        // without opening a fresh conversation in $HOME — keep them read-only.
        let missing_resume_info = cwd.trim().is_empty() || acp_session_id.is_none();
        let rec = PersistedAcpSession {
            v: 1,
            id: sid.to_string(),
            name,
            agent_id: agent_id.clone(),
            agent_name: agent_id,
            cwd,
            permission_mode: "ask".into(),
            acp_session_id,
            supports_load_session: !missing_resume_info,
            explicitly_killed: is_exited || missing_resume_info,
            next_seq: 1,
            next_turn_id: 1,
            next_perm_id: 1,
            next_queue_id: 1,
            ..Default::default()
        };
        let Some(session) = self.build_sleeping_session_from_persisted(rec) else {
            return false;
        };
        if catalog.is_deleted_on_disk(sid) {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.rehydratable_ids.remove(sid);
            return false;
        }
        let inserted = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !inner.rehydratable_ids.remove(sid) || inner.sessions.contains_key(sid) {
                false
            } else {
                inner.sessions.insert(sid.to_string(), session.clone());
                true
            }
        };
        if inserted {
            let _ = session.persist_to_disk();
            session.notify_catalog();
        }
        inserted
    }

    pub(crate) fn has_session(&self, sid: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.sessions.contains_key(sid)
    }

    pub(crate) fn is_running(&self, sid: &str) -> bool {
        let Some(session) = self.get_session(sid) else {
            return false;
        };
        session
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
    }

    pub(crate) fn get_session(&self, sid: &str) -> Option<Arc<AcpSession>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .get(sid)
            .cloned()
    }

    // The holder excludes new requests until this check and the exit decision complete.
    pub(crate) fn prepare_holder_upgrade(&self) -> bool {
        if self.has_pending_work() {
            return false;
        }
        let sessions = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !inner.starting.is_empty() {
                return false;
            }
            inner.sessions.values().cloned().collect::<Vec<_>>()
        };
        let ready = || sessions.iter().all(|session| {
            let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
            !st.running || (session.store_dir.is_some()
                && !session.wake_task_active.load(Ordering::Acquire)
                && st.can_hibernate_for_upgrade())
        });
        if !ready() {
            return false;
        }
        for session in &sessions {
            if session.state.lock().unwrap_or_else(|e| e.into_inner()).running
                && let Err(error) = session.persist_to_disk()
            {
                tracing::warn!(%error, "holder upgrade deferred: cannot save ACP session");
                return false;
            }
        }
        !self.has_pending_work() && ready()
    }

    pub(crate) fn live_session_ids(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<String> = inner
            .sessions
            .values()
            .filter(|s| s.state.lock().unwrap_or_else(|e| e.into_inner()).running)
            .map(|s| s.id.clone())
            .collect();
        for sid in &inner.starting {
            if !ids.contains(sid) {
                ids.push(sid.clone());
            }
        }
        ids
    }

    pub(crate) fn live_snapshots(&self) -> Vec<AcpCatalogSnapshot> {
        let sessions: Vec<Arc<AcpSession>> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .values()
            .cloned()
            .collect();
        sessions.into_iter().map(|s| s.catalog_snapshot()).collect()
    }

    pub(crate) fn acknowledge_activity(&self, sid: &str) {
        if let Some(session) = self.get_session(sid) {
            let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
            st.activity_completed_unread = false;
        }
    }

    pub(crate) fn rename_session(&self, sid: &str, name: String) {
        let Some(session) = self.get_session(sid) else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                session.handle_rename_session(name).await;
            });
        }
    }

    pub(crate) fn set_keep_alive(&self, sid: &str, keep_alive: bool) -> bool {
        let Some(session) = self.get_session(sid) else {
            return false;
        };
        session.apply_keep_alive(keep_alive);
        true
    }

    pub(crate) fn handoff_info(&self, sid: &str) -> Result<AcpHandoffInfo, String> {
        let sid = sid.trim();
        if sid.is_empty() {
            return Err("session_id is required".into());
        }
        let (agent_id, agent_name, name, cwd, acp_session_id): (
            String,
            String,
            String,
            String,
            Option<String>,
        ) = if let Some(session) = self.get_session(sid) {
            let snap = session.catalog_snapshot();
            (
                snap.agent_id,
                snap.agent_name,
                snap.name,
                snap.cwd,
                snap.acp_session_id,
            )
        } else if let Some(ref store_dir) = self.store_dir
            && let Ok(raw) = std::fs::read(persisted_session_path(store_dir, sid))
            && let Ok(rec) = serde_json::from_slice::<PersistedAcpSession>(&raw)
        {
            (
                rec.agent_id,
                rec.agent_name,
                rec.name,
                rec.cwd,
                rec.acp_session_id,
            )
        } else {
            return Err("ACP session not found".into());
        };
        let agent_session_file = acp_session_id
            .as_deref()
            .and_then(|acp_sid| session_list::find_native_agent_session_file(&agent_id, acp_sid))
            .map(|p| p.to_string_lossy().into_owned());
        let omt_history_file = self.store_dir.as_ref().and_then(|dir| {
            let p = crate::acp::history_archive::persisted_history_archive_path(dir, sid);
            p.is_file().then(|| p.to_string_lossy().into_owned())
        });
        Ok(AcpHandoffInfo {
            session_id: sid.to_string(),
            agent_id,
            agent_name,
            name,
            cwd,
            acp_session_id,
            agent_session_file,
            omt_history_file,
        })
    }

    pub(crate) fn current_policy(&self) -> AcpPolicy {
        match &self.policy_path {
            Some(p) => read_acp_policy_at(p),
            None => {
                let mut policy = AcpPolicy::default();
                if let Ok(raw) = std::env::var("OMT_ACP_IDLE_SLEEP_SECS")
                    && let Ok(secs) = raw.trim().parse::<u64>()
                {
                    policy.idle_sleep_secs = secs;
                }
                policy
            }
        }
    }

    pub(crate) fn set_policy(&self, policy: AcpPolicy) -> Result<AcpPolicy, String> {
        let valid = policy.validate()?;
        if let Some(path) = &self.policy_path {
            write_acp_policy_at(path, valid.clone())?;
        }
        Ok(valid)
    }

    pub(crate) fn memory_stats(&self) -> AcpMemoryStats {
        let policy = self.current_policy();
        let sessions: Vec<Arc<AcpSession>> = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.sessions.values().cloned().collect()
        };
        let mut awake: Vec<(u32, bool)> = Vec::new();
        for sess in sessions {
            let st = sess.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.running && !st.sleeping {
                awake.push((st.pid, st.keep_alive));
            }
        }
        let pids: Vec<u32> = awake.iter().map(|(pid, _)| *pid).collect();
        let rss_by_root = sample_process_tree_rss_bytes(&pids);
        let total_system = system_total_memory_bytes();
        compute_memory_stats(policy, total_system, &awake, &rss_by_root)
    }

    pub(crate) fn ensure_reaper_started(self: &Arc<Self>) {
        if self
            .reaper_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let mgr = Arc::clone(self);
            handle.spawn(async move {
                mgr.run_manager_reaper().await;
            });
        } else {
            self.reaper_started.store(false, Ordering::Release);
        }
    }

    async fn run_manager_reaper(self: Arc<Self>) {
        loop {
            let policy = self.current_policy();
            let poll_secs = if policy.idle_sleep_secs > 0 && policy.idle_sleep_secs < 15 {
                policy.idle_sleep_secs.max(1)
            } else {
                15
            };
            tokio::time::sleep(Duration::from_secs(poll_secs)).await;
            self.run_reaper_tick().await;
        }
    }

    async fn run_reaper_tick(self: &Arc<Self>) {
        let policy = self.current_policy();
        let sessions: Vec<Arc<AcpSession>> = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.sessions.values().cloned().collect()
        };
        if sessions.is_empty() {
            return;
        }
        struct AwakeSession {
            sess: Arc<AcpSession>,
            pid: u32,
            last_activity_ms: u64,
            eligible: bool,
            keep_alive: bool,
            child_gen: u64,
        }
        let mut awake: Vec<AwakeSession> = Vec::new();
        for sess in sessions {
            let st = sess.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running || st.sleeping {
                continue;
            }
            awake.push(AwakeSession {
                pid: st.pid,
                last_activity_ms: st.last_activity_ms,
                eligible: st.background_reap_eligible(),
                keep_alive: st.keep_alive,
                child_gen: st.child_gen,
                sess: sess.clone(),
            });
        }
        if awake.is_empty() {
            return;
        }
        let need_rss = policy.memory_budget_pct > 0;
        let (total_ram, rss_by_pid) = if need_rss {
            let pids: Vec<u32> = awake.iter().map(|a| a.pid).collect();
            tokio::task::spawn_blocking(move || {
                (
                    system_total_memory_bytes(),
                    sample_process_tree_rss_bytes(&pids),
                )
            })
            .await
            .unwrap_or_default()
        } else {
            (0, HashMap::new())
        };
        let candidates: Vec<EvictionCandidate> = awake
            .iter()
            .map(|a| EvictionCandidate {
                id: a.sess.id.clone(),
                last_activity_ms: a.last_activity_ms,
                rss_bytes: rss_by_pid.get(&a.pid).copied().unwrap_or(0),
                eligible: a.eligible,
                keep_alive: a.keep_alive,
            })
            .collect();
        let plan = plan_evictions(policy.clone(), total_ram, now_ms(), &candidates);
        for (sid, reason) in plan {
            let Some(meta) = awake.iter().find(|a| a.sess.id == sid) else {
                continue;
            };
            let Some(sess) = self.get_session(&sid) else {
                continue;
            };
            let idle_ms = eviction_idle_ms(&policy, reason);
            let slept = sess
                .sleep_reaped_if_eligible(
                    reason,
                    meta.last_activity_ms,
                    meta.child_gen,
                    idle_ms,
                )
                .await;
            if !slept {
                tracing::debug!(
                    sid = %sid,
                    reason,
                    "skipping eviction; state changed after planning"
                );
            }
        }
    }

    fn sibling_sessions_for_agent(&self, exclude_sid: &str, agent_id: &str) -> Vec<Arc<AcpSession>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .sessions
            .iter()
            .filter(|(id, sess)| {
                id.as_str() != exclude_sid && sess.agent_id.eq_ignore_ascii_case(agent_id)
            })
            .map(|(_, sess)| Arc::clone(sess))
            .collect()
    }

    async fn release_conflicting_sessions(
        candidates: Vec<Arc<AcpSession>>,
        exclude_sid: &str,
        target_acp_sid: &str,
    ) -> Result<(), String> {
        for other in candidates {
            let conflict = {
                let st = other.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.running || st.sleeping || st.acp_session_id.as_deref() != Some(target_acp_sid)
                {
                    None
                } else {
                    Some(
                        st.turn_active
                            || !st.queued_prompts.is_empty()
                            || st.prompt_dispatch.is_some()
                            || st.has_active_background_tasks(),
                    )
                }
            };
            match conflict {
                Some(true) => {
                    return Err(format!(
                        "Historical session {target_acp_sid} is currently busy in another active session ({}). Wait for it to finish, or use Fork instead.",
                        other.id
                    ));
                }
                Some(false) => {
                    tracing::info!(
                        from_sid = %other.id,
                        to_sid = %exclude_sid,
                        acp_session_id = %target_acp_sid,
                        "sleeping idle sibling ACP session to release exclusive session lock before resume"
                    );
                    if !other.sleep_idle_with_reason("resume_handoff").await {
                        let still_holds_target = {
                            let st = other.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.running
                                && !st.sleeping
                                && st.acp_session_id.as_deref() == Some(target_acp_sid)
                        };
                        if still_holds_target {
                            return Err(format!(
                                "Historical session {target_acp_sid} is currently busy in another active session ({}). Wait for it to finish, or use Fork instead.",
                                other.id
                            ));
                        }
                    }
                }
                None => {}
            }
        }
        Ok(())
    }

    pub(crate) async fn release_conflicting_session_for_resume(
        &self,
        exclude_sid: &str,
        agent_id: &str,
        target_acp_sid: &str,
    ) -> Result<(), String> {
        let candidates = self.sibling_sessions_for_agent(exclude_sid, agent_id);
        Self::release_conflicting_sessions(candidates, exclude_sid, target_acp_sid).await
    }

    fn resolve_fork_parent_for_new_session(
        &self,
        exclude_sid: &str,
        agent_id: &str,
        target_acp_sid: &str,
        explicit_fork: bool,
        new_provider_id: Option<&str>,
    ) -> Option<(ForkParent, Vec<ForkAncestorSegment>)> {
        let store_dir = self.store_dir.as_deref()?;
        let candidates = self.sibling_sessions_for_agent(exclude_sid, agent_id);
        let mut best_live: Option<(Arc<AcpSession>, ForkParent, bool)> = None;
        for other in candidates {
            let candidate = {
                let st = other.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.deleted || st.acp_session_id.as_deref() != Some(target_acp_sid) {
                    None
                } else {
                    let cross_provider_codex_fork = !explicit_fork
                        && agent_id.eq_ignore_ascii_case("codex")
                        && st.provider_id.as_deref() != new_provider_id;
                    if !explicit_fork && !cross_provider_codex_fork {
                        None
                    } else {
                        st.history_archive
                            .as_ref()
                            .and_then(|archive| archive.last_seq())
                            .filter(|&seq| seq > 0)
                            .map(|cutoff_seq| {
                                let name = st
                                    .synced_session_name
                                    .as_deref()
                                    .unwrap_or(&other.name)
                                    .trim();
                                (
                                    ForkParent {
                                        session_id: other.id.clone(),
                                        cutoff_seq,
                                        acp_session_id: Some(target_acp_sid.to_string()),
                                        session_name: (!name.is_empty()).then(|| name.to_string()),
                                    },
                                    st.fork_parent.is_some(),
                                )
                            })
                    }
                }
            };
            if let Some((fp, has_gp)) = candidate
                && best_live
                    .as_ref()
                    .is_none_or(|(_, cur, _)| fp.cutoff_seq > cur.cutoff_seq)
            {
                best_live = Some((other, fp, has_gp));
            }
        }
        if let Some((parent_sess, fp, has_gp)) = best_live {
            if has_gp {
                // Ensure chained fork metadata on the parent is persisted so ancestor
                // resolution can walk grandparent links cleanly.
                let _ = parent_sess.persist_to_disk();
            }
            let ancestors = resolve_fork_ancestors(store_dir, &fp);
            if !ancestors.is_empty() {
                return Some((fp, ancestors));
            }
        }
        if explicit_fork {
            return find_fork_parent_on_disk(store_dir, exclude_sid, agent_id, target_acp_sid);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_session(
        self: &Arc<Self>,
        sid: String,
        name: String,
        cwd: String,
        create_args: AcpCreateArgs,
        extra_env: HashMap<String, String>,
        initial_viewer: Option<mpsc::Sender<TerminalMessage>>,
        holder_live_count: usize,
        max_alive: u64,
    ) -> Result<(Arc<AcpSession>, bool), String> {
        if let Some(existing) = self.get_session(&sid) {
            if let Some(tx) = initial_viewer {
                existing.subscribe_and_replay(tx, create_args.history_page_size);
            }
            return Ok((existing, false));
        }
        let descriptor = resolve_agent(&create_args.agent_id)?;
        let provider_id = create_args
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let requested_model_id = create_args
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let permission_mode = create_args.effective_permission_mode();
        let resume_target = create_args.resume_target();
        if let Some((ref target_sid, false)) = resume_target {
            self.release_conflicting_session_for_resume(&sid, &descriptor.id, target_sid)
                .await?;
        }
        self.create_session_with_descriptor_checked_with_model(
            sid,
            name,
            cwd,
            descriptor,
            create_args.initial_prompt,
            permission_mode,
            provider_id,
            requested_model_id,
            resume_target,
            create_args.user_set_name,
            extra_env,
            initial_viewer.map(|tx| (tx, create_args.history_page_size)),
            holder_live_count,
            max_alive,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(all(test, unix))]
    pub(crate) async fn create_session_with_descriptor(
        self: &Arc<Self>,
        sid: String,
        name: String,
        cwd: String,
        descriptor: AcpAgentDescriptor,
        initial_prompt: String,
        extra_env: HashMap<String, String>,
        initial_viewer: Option<mpsc::Sender<TerminalMessage>>,
    ) -> Result<Arc<AcpSession>, String> {
        let (session, _) = self
            .create_session_with_descriptor_checked(
                sid,
                name,
                cwd,
                descriptor,
                initial_prompt,
                AcpPermissionMode::Ask,
                None,
                None,
                extra_env,
                initial_viewer.map(|tx| (tx, 0)),
                0,
                0,
            )
            .await?;
        Ok(session)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn create_session_with_descriptor_checked(
        self: &Arc<Self>,
        sid: String,
        name: String,
        cwd: String,
        descriptor: AcpAgentDescriptor,
        initial_prompt: String,
        permission_mode: AcpPermissionMode,
        provider_id: Option<String>,
        resume_target: Option<(String, bool)>,
        extra_env: HashMap<String, String>,
        initial_viewer: Option<(mpsc::Sender<TerminalMessage>, usize)>,
        holder_live_count: usize,
        max_alive: u64,
    ) -> Result<(Arc<AcpSession>, bool), String> {
        self.create_session_with_descriptor_checked_with_model(
            sid,
            name,
            cwd,
            descriptor,
            initial_prompt,
            permission_mode,
            provider_id,
            None,
            resume_target,
            false,
            extra_env,
            initial_viewer,
            holder_live_count,
            max_alive,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn create_session_with_descriptor_checked_with_model(
        self: &Arc<Self>,
        sid: String,
        name: String,
        cwd: String,
        descriptor: AcpAgentDescriptor,
        initial_prompt: String,
        permission_mode: AcpPermissionMode,
        provider_id: Option<String>,
        requested_model_id: Option<String>,
        resume_target: Option<(String, bool)>,
        user_set_name: bool,
        extra_env: HashMap<String, String>,
        initial_viewer: Option<(mpsc::Sender<TerminalMessage>, usize)>,
        holder_live_count: usize,
        max_alive: u64,
    ) -> Result<(Arc<AcpSession>, bool), String> {
        if sid.is_empty() || sid.len() > 128 {
            return Err("invalid ACP session id".into());
        }
        // Atomically check existing session, quota cap, and reserve `sid` under one lock.
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = inner.sessions.get(&sid).cloned() {
                drop(inner);
                if let Some((tx, page_size)) = initial_viewer {
                    existing.subscribe_and_replay(tx, page_size);
                }
                return Ok((existing, false));
            }
            if max_alive > 0 {
                let running_acp = inner
                    .sessions
                    .values()
                    .filter(|s| s.state.lock().unwrap_or_else(|e| e.into_inner()).running)
                    .count();
                let total_alive = holder_live_count + running_acp + inner.starting.len();
                if total_alive as u64 >= max_alive {
                    return Err(format!(
                        "{total_alive} alive session(s) >= cap {max_alive} (device-side limit)"
                    ));
                }
            }
            if !inner.starting.insert(sid.clone()) {
                return Err(format!("ACP session '{sid}' is already starting"));
            }
        }
        let mut guard = StartingGuard {
            inner: &self.inner,
            sid: sid.clone(),
            armed: true,
        };

        let resolved_cwd = resolve_cwd(&cwd)?;
        #[cfg(unix)]
        let cwd_dir_fd = open_cwd_dir_fd(&resolved_cwd)?;
        let display_name = if name.trim().is_empty() {
            descriptor.name.clone()
        } else {
            name.trim().to_string()
        };
        let initial_custom_name = if user_set_name && !name.trim().is_empty() {
            let clean = name
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (!clean.is_empty()).then_some(clean)
        } else {
            None
        };

        let mut command = agent_command(
            &descriptor,
            &extra_env,
            &resolved_cwd,
            provider_id.is_some(),
        )?;
        let perm_epoch = generate_perm_epoch()?;
        let history_epoch = generate_perm_epoch()?;

        // Bind LLM proxy ONLY AFTER atomically reserving `sid` in `inner.starting`,
        // so concurrent creates for the same SID can never clobber the winner's token.
        let mut llm_proxy: Option<Arc<crate::llm_proxy::LlmProxy>> = None;
        let mut initial_lease_token: Option<String> = None;
        let mut initial_proxy_env: Option<HashMap<String, String>> = None;
        let mut initial_default_model: Option<String> = None;
        let mut routed_model = None;
        let normalized_requested_model = requested_model_id
            .filter(|_| provider_id.is_none() || !is_antigravity(&descriptor.id))
            .map(|raw| {
                if provider_id.is_some()
                    && agent_uses_proxy_model_catalog(&descriptor.id)
                    && !raw.starts_with("omt-proxy/")
                {
                    format!("omt-proxy/{raw}")
                } else {
                    raw
                }
            });
        if let Some(ref pid) = provider_id {
            let provider = crate::llm_proxy::resolve_provider_for_agent(pid, &descriptor.id)?;
            initial_default_model =
                crate::llm_proxy::effective_default_model_for_agent(&provider, &descriptor.id);
            let proxy = crate::llm_proxy::LlmProxy::global().await?;
            let AgentProxyBinding {
                token: tok,
                env: mut proxy_env,
                args: proxy_args,
                routed_model: route,
            } = proxy.bind_session_lease_for_agent(
                &sid,
                &descriptor.id,
                provider,
                normalized_requested_model.as_deref(),
                command.as_std(),
            )?;
            if let Err(error) = crate::acp_registry::configure_codex_proxy_launcher(
                &descriptor.command,
                &[&extra_env, &descriptor.env],
                &mut proxy_env,
            ) {
                proxy.revoke_token(&tok);
                return Err(error);
            }
            crate::llm_proxy::strip_proxy_env(command.as_std_mut());
            routed_model = route;
            command.envs(&proxy_env).args(proxy_args);
            initial_proxy_env = Some(proxy_env);
            llm_proxy = Some(proxy);
            initial_lease_token = Some(tok);
        }

        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                if let (Some(proxy), Some(tok)) = (llm_proxy.as_ref(), initial_lease_token.as_deref()) {
                    proxy.revoke_token(tok);
                }
                return Err(format!(
                    "failed to launch ACP agent '{}' ({}): {err}",
                    descriptor.name, descriptor.command
                ));
            }
        };
        let pid = child.id().unwrap_or(0);
        let child_stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                if let (Some(proxy), Some(tok)) = (llm_proxy.as_ref(), initial_lease_token.as_deref()) {
                    proxy.revoke_token(tok);
                }
                return Err("ACP child stdin unavailable".to_string());
            }
        };
        let child_stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                if let (Some(proxy), Some(tok)) = (llm_proxy.as_ref(), initial_lease_token.as_deref()) {
                    proxy.revoke_token(tok);
                }
                return Err("ACP child stdout unavailable".to_string());
            }
        };
        let child_stderr = child.stderr.take();

        let initial_active_lease = match (llm_proxy, initial_lease_token) {
            (Some(proxy), Some(tok)) => Some((proxy, tok)),
            _ => None,
        };
        let initial_fork_link = resume_target.as_ref().and_then(|(target_sid, do_fork)| {
            self.resolve_fork_parent_for_new_session(
                &sid,
                &descriptor.id,
                target_sid,
                *do_fork,
                provider_id.as_deref(),
            )
        });
        let (initial_next_seq, initial_fork_parent, initial_fork_ancestors) = match initial_fork_link {
            Some((fp, ancestors)) => (fp.cutoff_seq.saturating_add(1).max(1), Some(fp), ancestors),
            None => (1, None, Vec::new()),
        };
        let fork_boundary_notice = initial_fork_parent
            .as_ref()
            .map(|fp| fork_boundary_notice_event(Some(fp)));

        let cwd_string = crate::device_paths::display_directory(&resolved_cwd);
        let session = Arc::new(AcpSession {
            id: sid.clone(),
            name: display_name,
            agent_id: descriptor.id.clone(),
            agent_name: descriptor.name.clone(),
            extra_env,
            perm_epoch,
            #[cfg(test)]
            test_descriptor: StdMutex::new(Some(descriptor.clone())),
            resume_lock: Arc::new(Mutex::new(())),
            mode_lock: Arc::new(Mutex::new(())),
            login: StdMutex::new(None),
            sub_term: StdMutex::new(None),
            wake_task_active: AtomicBool::new(false),
            persist_lock: StdMutex::new(()),
            dispatch_changed: Notify::new(),
            goal_changed: Notify::new(),
            auto_retry_cancel: Arc::new(Notify::new()),
            auto_retry_now: Arc::new(Notify::new()),
            cwd_canonical: StdMutex::new(Some(resolved_cwd)),
            #[cfg(unix)]
            cwd_dir_fd: StdMutex::new(Some(cwd_dir_fd)),
            stdin: Arc::new(Mutex::new(Some(child_stdin))),
            child: Arc::new(Mutex::new(Some(child))),
            next_rpc_id: AtomicU64::new(1),
            next_turn_id: AtomicU64::new(1),
            next_perm_id: AtomicU64::new(1),
            next_queue_id: AtomicU64::new(1),
            pending_rpc: Arc::new(StdMutex::new(HashMap::new())),
            state: Arc::new(StdMutex::new(SessionState {
                cwd: cwd_string,
                next_seq: initial_next_seq,
                history_epoch,
                history_archive: self.store_dir.as_ref().map(|dir| {
                    crate::acp::history_archive::AcpHistoryArchive::create_fresh(
                        crate::acp::history_archive::persisted_history_archive_path(dir, &sid),
                    )
                }),
                fork_parent: initial_fork_parent,
                fork_ancestors: initial_fork_ancestors,
                selected_model_id: normalized_requested_model.clone().or(initial_default_model),
                requested_model_id: normalized_requested_model,
                provider_id: provider_id.clone(),
                permission_mode,
                agent_state: "starting".into(),
                running: true,
                pid,
                active_lease: initial_active_lease,
                active_proxy_env: initial_proxy_env,
                synced_session_name: initial_custom_name.clone(),
                omt_name_pinned: initial_custom_name.is_some(),
                child_gen: 1,
                last_activity_ms: now_ms(),
                ..Default::default()
            })),
            catalog: self.catalog.clone(),
            store_dir: self.store_dir.clone(),
        });

        let init_timeout = init_timeout_for_command(&descriptor.command);
        let is_npx_launch = is_npx_command(&descriptor.command);

        if let Some((tx, page_size)) = initial_viewer {
            session.subscribe_and_replay(tx, page_size);
        }
        session.emit_startup_step(
            "spawning",
            if is_npx_launch {
                format!(
                    "Launching {} adapter (first run may download package)…",
                    descriptor.name
                )
            } else {
                format!("Launching {} process…", descriptor.name)
            },
        );
        session.emit_event(json!({
            "type": "agent_status",
            "state": "starting",
            "agent_id": descriptor.id,
            "agent_name": descriptor.name,
            "cwd": session.current_cwd(),
            "permission_mode": session.permission_mode().as_str(),
            "yolo": session.permission_mode() == AcpPermissionMode::Yolo,
            "provider_id": provider_id,
        }));
        if let Some(notice) = fork_boundary_notice {
            session.emit_event(notice);
            let _ = session.persist_to_disk();
        }

        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.starting.remove(&sid);
            inner.sessions.insert(sid.clone(), session.clone());
            guard.armed = false;
        }
        session.notify_catalog();

        let stderr_task = session.monitor_stderr(child_stderr, 1);
        let reader_session = session.clone();
        tokio::spawn(async move {
            reader_session.run_stdout_loop(child_stdout, 1, routed_model).await;
        });

        let exit_session = session.clone();
        tokio::spawn(async move {
            exit_session.wait_for_exit(1).await;
        });

        self.ensure_reaper_started();
        session.ensure_idle_reaper_started();

        let has_provider = provider_id.is_some();
        let init_session = session.clone();
        let prompt_after_init = initial_prompt.trim().to_string();
        tokio::spawn(async move {
            'startup: {
                if let Err(err) = init_session
                    .initialize_and_open_session(init_timeout, resume_target.clone(), prompt_after_init.is_empty())
                    .await
                {
                    if let Some(issue) = classify_startup_auth_issue(&descriptor.id, has_provider, &err)
                        && init_session.await_login(issue, 1, resume_target).await
                    {
                        break 'startup;
                    }
                    let issue = startup_issue(stderr_task).await;
                    let stderr_cat = {
                        let st = init_session.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.last_stderr_category
                    };
                    let dependency = issue.as_ref().map(|issue| issue.code);
                    let full_err = issue.map(|issue| issue.message).unwrap_or_else(|| match stderr_cat {
                        Some(cat) => format!("{err} (category: {cat})"),
                        None => err,
                    });
                    tracing::warn!(
                        sid = %init_session.id,
                        category = ?stderr_cat,
                        err = %full_err,
                        "ACP handshake failed"
                    );
                    let mut event = json!({"type": "turn_error", "message": full_err});
                    if let Some(code) = dependency {
                        event["dependency_issue"] = json!(code);
                    } else if stderr_cat == Some("missing_optional_dependency")
                        && full_err.starts_with("ACP 'initialize' error:")
                    {
                        event["dependency_issue"] = json!(npx_repair::diagnosis(&descriptor).await);
                    } else if stderr_cat == Some("npm_version_unavailable")
                        && npx_repair::target(&descriptor).is_some()
                    {
                        event["dependency_issue"] = json!("npx_version_unavailable");
                    } else if full_err.starts_with("ACP request 'initialize' timed out")
                        && npx_repair::target(&descriptor).is_some()
                    {
                        event["dependency_issue"] =
                            json!(npx_repair::diagnosis_timeout(&descriptor).await);
                    }
                    if let Some(auth_issue) =
                        classify_startup_auth_issue(&descriptor.id, has_provider, &full_err)
                    {
                        event["auth_issue"] = json!(auth_issue);
                    }
                    // Cache inspection can outlive the child. Never move a finalized
                    // session back to "error" or fail a replacement generation.
                    let exited = {
                        let mut st = init_session.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen != 1 || st.explicit_kill {
                            return;
                        }
                        st.record_startup_error(event)
                    };
                    if exited {
                        let _ = init_session.persist_to_disk();
                    } else {
                        init_session.notify_catalog();
                        init_session.kill().await;
                    }
                    return;
                }
            }
            if init_session
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .supports_quota_status
            {
                init_session.spawn_refresh_subscription_quota(false);
            }
            if let Some(custom_name) = initial_custom_name {
                init_session
                    .apply_initial_user_session_name(custom_name)
                    .await;
            }
            if prompt_after_init.is_empty() {
                init_session.set_agent_state("idle");
            } else {
                if let Err(err) = init_session.queue_prompt(prompt_after_init, Vec::new(), None, true, false) {
                    init_session.emit_event(json!({"type": "turn_error", "message": err}));
                }
                let mut st = init_session.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.running && st.agent_state == "starting" {
                    st.agent_state = "idle".into();
                    st.emit_event(json!({"type": "agent_status", "state": "idle"}));
                }
            }
            init_session.drain_next_queued_prompt();
        });

        Ok((session, true))
    }

    #[cfg(test)]
    pub(crate) async fn handle_input(
        &self,
        sid: &str,
        data: &str,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
    ) -> bool {
        let Some(session) = self.get_session(sid) else {
            return false;
        };
        if let Some(cmd) = session.parse_viewer_command(data) {
            session.handle_viewer_command(cmd, viewer_tx).await;
        }
        true
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        Arc::strong_count(&self.in_flight) > 1
    }

    pub(crate) fn spawn_tracked(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        let pending = self.in_flight.clone();
        tokio::spawn(async move {
            let _pending = pending;
            work.await;
        });
    }

    /// Synchronously claims `provider_switching` on the caller's socket-read
    /// task for `SetProvider` commands BEFORE spawning the async handler so a
    /// back-to-back `Prompt` frame on the same connection can never overtake a
    /// provider switch.
    pub(crate) fn dispatch_input(
        &self,
        sid: String,
        raw: String,
        viewer_tx: mpsc::Sender<TerminalMessage>,
    ) {
        let Some(session) = self.get_session(&sid) else {
            return;
        };
        let Some(cmd) = session.parse_viewer_command(&raw) else {
            return;
        };
        match cmd {
            ViewerCommand::SetProvider { provider_id } => {
                if session.try_preclaim_provider_switch() {
                    self.spawn_tracked(async move {
                        session.switch_provider(provider_id).await;
                    });
                }
            }
            ViewerCommand::NewSession => {
                if session.try_preclaim_session_switch(false) {
                    self.spawn_tracked(async move {
                        session.new_agent_session().await;
                    });
                }
            }
            ViewerCommand::LoadSession {
                session_id,
                cwd,
                fork,
                title,
                silent,
            } => {
                if session.try_preclaim_session_switch(true) {
                    let siblings = if fork {
                        Vec::new()
                    } else {
                        self.sibling_sessions_for_agent(&session.id, &session.agent_id)
                    };
                    self.spawn_tracked(async move {
                        if !fork
                            && let Err(err) = AcpManager::release_conflicting_sessions(
                                siblings,
                                &session.id,
                                &session_id,
                            )
                            .await
                        {
                            {
                                let mut st =
                                    session.state.lock().unwrap_or_else(|e| e.into_inner());
                                st.clear_replay_on_abort();
                            }
                            if !silent {
                                session.emit_event(json!({
                                    "type": "turn_error",
                                    "message": err,
                                }));
                            }
                            return;
                        }
                        session
                            .load_external_session_with_options(session_id, cwd, fork, title, silent)
                            .await;
                    });
                }
            }
            ViewerCommand::SetCwd { cwd } => {
                if session.try_preclaim_provider_switch() {
                    self.spawn_tracked(async move {
                        session.change_cwd(cwd).await;
                    });
                }
            }
            cmd => {
                self.spawn_tracked(async move {
                    session.handle_viewer_command(cmd, &viewer_tx).await;
                });
            }
        }
    }

    pub(crate) async fn list_agent_sessions_with_options(
        &self,
        agent_id: &str,
        cwd: Option<&str>,
        cursor: Option<&str>,
        force_refresh: bool,
    ) -> Result<AcpSessionListPage, String> {
        let key = session_list_cache_key(agent_id, cwd, cursor);
        if !force_refresh && let Some(cached) = session_list_cache_get(&key) {
            return Ok(cached);
        }
        let live_candidate = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .sessions
                .values()
                .find(|s| {
                    if !s.agent_id.eq_ignore_ascii_case(agent_id.trim()) {
                        return false;
                    }
                    let st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.running && !st.sleeping && !st.resuming && st.acp_session_id.is_some()
                })
                .cloned()
        };
        if let Some(sess) = live_candidate {
            match sess.query_session_list(cwd, cursor).await {
                Ok(page) => {
                    session_list_cache_put(key, page.clone());
                    return Ok(page);
                }
                Err(err) if is_rpc_timeout_err(&err) => return Err(err),
                Err(_) => {}
            }
        }
        list_agent_sessions_ephemeral_cached(agent_id, cwd, cursor, force_refresh).await
    }

    pub(crate) fn subscribe_and_replay(
        &self,
        sid: &str,
        viewer_tx: mpsc::Sender<TerminalMessage>,
        history_page_size: usize,
    ) -> bool {
        let Some(session) = self.get_session(sid) else {
            return false;
        };
        session.subscribe_and_replay(viewer_tx, history_page_size);
        session.wake_if_needed();
        true
    }

    pub(crate) async fn kill_session(&self, sid: &str) -> bool {
        let Some(session) = self.get_session(sid) else {
            return false;
        };
        session.kill().await;
        true
    }

    /// Kill AND permanently remove the ACP session from memory and disk (used on catalog Delete/purge).
    pub(crate) async fn purge_session(&self, sid: &str) -> bool {
        let removed = {
            // Serialize against `try_rehydrate_from_catalog` so a concurrent viewer
            // cannot re-insert and re-persist this session after deletion begins.
            let _rguard = self.rehydrate_lock.lock().unwrap_or_else(|e| e.into_inner());
            let removed = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.rehydratable_ids.remove(sid);
                inner.sessions.remove(sid)
            };
            if let Some(ref session) = removed {
                let _pguard = session.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
                {
                    let mut st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.deleted = true;
                    st.history_archive = None;
                }
                if let Some(ref dir) = self.store_dir {
                    let _ = std::fs::remove_file(persisted_session_path(dir, sid));
                    let _ = std::fs::remove_file(
                        crate::acp::history_archive::persisted_history_archive_path(dir, sid),
                    );
                }
            } else if let Some(ref dir) = self.store_dir {
                let _ = std::fs::remove_file(persisted_session_path(dir, sid));
                let _ = std::fs::remove_file(
                    crate::acp::history_archive::persisted_history_archive_path(dir, sid),
                );
            }
            removed
        };
        if let Some(session) = removed {
            session.kill().await;
            return true;
        }
        false
    }

    /// Gracefully hibernate and persist all live ACP sessions on `omtc` shutdown /
    /// transport takeover so they survive upgrades/restarts and resume seamlessly
    /// via their saved `acp_session_id` on next attach.
    pub(crate) async fn shutdown_all(&self) {
        let sessions: Vec<Arc<AcpSession>> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.sessions.drain().map(|(_, s)| s).collect()
        };
        for session in sessions {
            session.hibernate_for_shutdown().await;
        }
    }
}
