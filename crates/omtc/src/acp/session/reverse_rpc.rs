use super::*;

impl AcpSession {
    fn verify_reverse_rpc_session_id(&self, params: &Value) -> Result<(), (i64, String)> {
        let Some(req_sid) = params
            .get("sessionId")
            .or_else(|| params.get("session_id"))
            .and_then(Value::as_str)
        else {
            return Ok(());
        };
        let expected = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .acp_session_id
            .clone();
        match expected.as_deref() {
            Some(exp) if exp == req_sid => Ok(()),
            _ => Err((-32602, format!("sessionId mismatch: '{req_sid}'"))),
        }
    }

    pub(in crate::acp) async fn handle_reverse_rpc(
        self: Arc<Self>,
        id: Value,
        method: &str,
        params: Value,
        my_gen: u64,
        captured_turn_id: Option<String>,
    ) {
        if let Err((code, msg)) = self.verify_reverse_rpc_session_id(&params) {
            self.send_rpc_error_checked(id, code, &msg, |st| {
                if st.child_gen != my_gen {
                    return Err("stale generation".into());
                }
                Ok(())
            })
            .await;
            return;
        }
        match method {
            "session/request_permission" => {
                self.handle_permission_request(id, params, my_gen, captured_turn_id)
                    .await;
            }
            "fs/read_text_file" => {
                let cwd_root_opt = self.cwd_canonical.lock().unwrap_or_else(|e| e.into_inner()).clone();
                #[cfg(unix)]
                let cwd_fd_opt = self.cwd_dir_fd.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let res = match cwd_root_opt {
                    Some(cwd_root) => {
                        #[cfg(unix)]
                        let Some(cwd_fd) = cwd_fd_opt else {
                            self.send_rpc_error_checked(id, -32000, "working directory unavailable", |st| {
                                if st.child_gen != my_gen { return Err("stale generation".into()); }
                                Ok(())
                            }).await;
                            return;
                        };
                        tokio::task::spawn_blocking(move || {
                            #[cfg(unix)]
                            {
                                handle_fs_read_confined_unix(&cwd_fd, &cwd_root, &params)
                            }
                            #[cfg(not(unix))]
                            {
                                handle_fs_read_confined(&cwd_root, &params)
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err((-32000, format!("fs read task failed: {e}"))))
                    }
                    None => Err((-32000, "working directory unavailable".into())),
                };
                match res {
                    Ok(content) => {
                        let _ = self
                            .send_rpc_result_checked(
                                id,
                                json!({ "content": content }),
                                |st| {
                                    if st.child_gen != my_gen {
                                        return Err("stale generation".into());
                                    }
                                    Ok(())
                                },
                            )
                            .await;
                    }
                    Err((code, msg)) => {
                        self.send_rpc_error_checked(id, code, &msg, |st| {
                            if st.child_gen != my_gen {
                                return Err("stale generation".into());
                            }
                            Ok(())
                        })
                        .await;
                    }
                }
            }
            "fs/write_text_file" => {
                let cwd_root_opt = self.cwd_canonical.lock().unwrap_or_else(|e| e.into_inner()).clone();
                #[cfg(unix)]
                let cwd_fd_opt = self.cwd_dir_fd.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let res = match cwd_root_opt {
                    Some(cwd_root) => {
                        #[cfg(unix)]
                        let Some(cwd_fd) = cwd_fd_opt else {
                            self.send_rpc_error_checked(id, -32000, "working directory unavailable", |st| {
                                if st.child_gen != my_gen { return Err("stale generation".into()); }
                                Ok(())
                            }).await;
                            return;
                        };
                        tokio::task::spawn_blocking(move || {
                            #[cfg(unix)]
                            {
                                handle_fs_write_confined_unix(&cwd_fd, &cwd_root, &params)
                            }
                            #[cfg(not(unix))]
                            {
                                handle_fs_write_confined(&cwd_root, &params)
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err((-32000, format!("fs write task failed: {e}"))))
                    }
                    None => Err((-32000, "working directory unavailable".into())),
                };
                match res {
                    Ok(()) => {
                        let _ = self
                            .send_rpc_result_checked(id, json!({}), |st| {
                                if st.child_gen != my_gen {
                                    return Err("stale generation".into());
                                }
                                Ok(())
                            })
                            .await;
                    }
                    Err((code, msg)) => {
                        self.send_rpc_error_checked(id, code, &msg, |st| {
                            if st.child_gen != my_gen {
                                return Err("stale generation".into());
                            }
                            Ok(())
                        })
                        .await;
                    }
                }
            }
            _ => {
                self.send_rpc_error_checked(
                    id,
                    -32601,
                    &format!("method not supported: {method}"),
                    |st| {
                        if st.child_gen != my_gen {
                            return Err("stale generation".into());
                        }
                        Ok(())
                    },
                )
                .await;
            }
        }
    }

    async fn handle_permission_request(
        &self,
        rpc_id: Value,
        params: Value,
        my_gen: u64,
        captured_turn_id: Option<String>,
    ) {
        let request_id = format!(
            "perm-{}-{}",
            self.perm_epoch,
            self.next_perm_id.fetch_add(1, Ordering::Relaxed)
        );
        let tool_call = params
            .get("toolCall")
            .or_else(|| params.get("tool_call"))
            .cloned()
            .unwrap_or(Value::Null);
        let tool_call_id = tool_call
            .get("toolCallId")
            .or_else(|| tool_call.get("tool_call_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let title = tool_call
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Tool approval requested")
            .to_string();
        let kind = tool_call
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("other")
            .to_string();
        let locations = normalize_locations(tool_call.get("locations"));
        let raw_input = truncate_json_value(
            tool_call
                .get("rawInput")
                .or_else(|| tool_call.get("raw_input")),
        );
        let content = normalize_tool_content(tool_call.get("content"));

        let mut options_out = Vec::new();
        let mut valid_option_ids = Vec::new();
        if let Some(arr) = params.get("options").and_then(Value::as_array) {
            for opt in arr {
                let Some(opt_id) = opt
                    .get("optionId")
                    .or_else(|| opt.get("option_id"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let name = opt.get("name").and_then(Value::as_str).unwrap_or(opt_id);
                let opt_kind = opt
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                valid_option_ids.push((opt_id.to_string(), name.to_string()));
                options_out.push(json!({
                    "option_id": opt_id,
                    "name": name,
                    "kind": opt_kind.unwrap_or(""),
                }));
            }
        }

        // Require an active non-empty turn for any permission approval (YOLO or manual).
        let Some(expected_turn_id) = captured_turn_id.filter(|t| !t.is_empty()) else {
            let _ = self
                .send_rpc_result_checked(
                    rpc_id,
                    json!({ "outcome": { "outcome": "cancelled" } }),
                    |st| {
                        if st.child_gen != my_gen {
                            return Err("stale generation".into());
                        }
                        Ok(())
                    },
                )
                .await;
            return;
        };

        // Auto-approval policy (v5.4.1):
        // - `yolo`: auto-approve all permission requests on an active turn.
        // - `auto_edit`: auto-approve workspace-scoped read/edit/search/think calls
        //   whose locations (when present) stay inside `self.cwd_canonical`.
        //   Execute/delete/move/fetch/other or out-of-workspace paths still ask.
        // - `ask`: always prompt the user.
        // Immediately enforce any pending/blocked downgrade locally even while
        // the agent's mode RPC is still in flight or rejected, so no tool call
        // on the active turn can be auto-approved in YOLO after the user asked to downgrade.
        let perm_mode = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.effective_local_mode()
        };
        let auto_approve = match perm_mode {
            AcpPermissionMode::Yolo => true,
            AcpPermissionMode::AutoEdit => self.is_auto_edit_safe(&kind, &tool_call),
            AcpPermissionMode::Ask => false,
        };
        if auto_approve && !options_out.is_empty() {
            // Both `auto_edit` and `yolo` can be downgraded to `ask` mid-session, so
            // only auto-select an option explicitly tagged `allow_once` — never grant
            // a permanent `allow_always` or an untagged option automatically.
            let best_idx = match perm_mode {
                AcpPermissionMode::AutoEdit | AcpPermissionMode::Yolo => options_out
                    .iter()
                    .position(|o| o.get("kind").and_then(Value::as_str) == Some("allow_once")),
                AcpPermissionMode::Ask => None,
            };
            if let Some(idx) = best_idx {
                let opt_id = options_out[idx]
                    .get("option_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let opt_name = options_out[idx]
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&opt_id)
                    .to_string();
                let turn_id = expected_turn_id.clone();
                let send_res = self
                    .send_rpc_result_checked(
                        rpc_id.clone(),
                        json!({
                            "outcome": {
                                "outcome": "selected",
                                "optionId": opt_id,
                            }
                        }),
                        |st| {
                            if !st.running
                                || !st.turn_active
                                || st.turn_cancelled
                                || st.child_gen != my_gen
                                || st.active_turn_id.as_deref() != Some(expected_turn_id.as_str())
                            {
                                return Err("permission turn no longer active".into());
                            }
                            if st.effective_local_mode() != perm_mode {
                                return Err("permission mode changed".into());
                            }
                            Ok(())
                        },
                    )
                    .await;
                match send_res {
                    Ok(()) => {
                        let req_ev = enforce_wire_event_budget(
                            json!({
                                "type": "permission_request",
                                "request_id": request_id,
                                "turn_id": turn_id,
                                "tool_call_id": tool_call_id,
                                "title": truncate_str(&title, 1024),
                                "kind": kind,
                                "locations": locations,
                                "raw_input": raw_input,
                                "content": content,
                                "options": options_out,
                            }),
                            MAX_WIRE_EVENT_BYTES,
                        );
                        self.emit_event(req_ev);
                        self.emit_event(json!({
                            "type": "permission_resolved",
                            "request_id": request_id,
                            "outcome": "selected",
                            "option_id": opt_id,
                            "option_name": opt_name,
                            "auto_approved": true,
                            "auto_approved_mode": perm_mode.as_str(),
                        }));
                        return;
                    }
                    Err(err) if err == "permission mode changed" => {
                        // Fall through to manual confirmation under the new permission mode.
                    }
                    Err(_) => {
                        let _ = self
                            .send_rpc_result_checked(
                                rpc_id,
                                json!({ "outcome": { "outcome": "cancelled" } }),
                                |st| {
                                    if st.child_gen != my_gen {
                                        return Err("stale generation".into());
                                    }
                                    Ok(())
                                },
                            )
                            .await;
                        return;
                    }
                }
            }
        }

        let allow_once_option = options_out
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some("allow_once"))
            .and_then(|o| {
                let oid = o.get("option_id")?.as_str()?.to_string();
                let oname = o.get("name").and_then(Value::as_str).unwrap_or(&oid).to_string();
                Some((oid, oname))
            });
        let (tx, rx) = oneshot::channel();
        let maybe_event = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running
                || !st.turn_active
                || st.turn_cancelled
                || st.child_gen != my_gen
                || st.active_turn_id.as_deref() != Some(expected_turn_id.as_str())
            {
                None
            } else {
                let turn_id = expected_turn_id.clone();
                let ev = enforce_wire_event_budget(
                    json!({
                        "type": "permission_request",
                        "request_id": request_id,
                        "turn_id": turn_id,
                        "tool_call_id": tool_call_id,
                        "title": truncate_str(&title, 1024),
                        "kind": kind,
                        "locations": locations,
                        "raw_input": raw_input,
                        "content": content,
                        "options": options_out,
                    }),
                    MAX_WIRE_EVENT_BYTES,
                );
                st.pending_permissions.insert(
                    request_id.clone(),
                    PendingPermission {
                        valid_option_ids: valid_option_ids.clone(),
                        allow_once_option: allow_once_option.clone(),
                        tool_kind: kind.clone(),
                        raw_tool_call: tool_call.clone(),
                        event: ev.clone(),
                        tx,
                    },
                );
                Some(ev)
            }
        };
        let Some(event) = maybe_event else {
            let _ = self
                .send_rpc_result_checked(
                    rpc_id,
                    json!({ "outcome": { "outcome": "cancelled" } }),
                    |st| {
                        if st.child_gen != my_gen {
                            return Err("stale generation".into());
                        }
                        Ok(())
                    },
                )
                .await;
            return;
        };

        self.emit_event(event.clone());
        self.set_agent_state("awaiting_permission");

        let mut rx = rx;
        loop {
            let decision = match rx.await {
                Ok(dec) => dec,
                Err(_) => PermissionDecision::Cancelled,
            };

            match decision {
                PermissionDecision::Selected {
                    option_id,
                    option_name,
                    auto_mode_rev,
                } => {
                    let downgraded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let downgraded_flag = downgraded.clone();
                    let sent = self
                        .send_rpc_result_checked(
                            rpc_id.clone(),
                            json!({
                                "outcome": {
                                    "outcome": "selected",
                                    "optionId": option_id,
                                }
                            }),
                            |st| {
                                if !st.running
                                    || !st.turn_active
                                    || st.turn_cancelled
                                    || st.child_gen != my_gen
                                    || st.active_turn_id.as_deref() != Some(expected_turn_id.as_str())
                                {
                                    return Err("permission turn no longer active".into());
                                }
                                if let Some((req_mode, req_rev)) = auto_mode_rev
                                    && (st.permission_mode != req_mode || st.perm_mode_rev != req_rev)
                                {
                                    downgraded_flag.store(true, Ordering::Relaxed);
                                    return Err("permission mode downgraded before write".into());
                                }
                                Ok(())
                            },
                        )
                        .await
                        .is_ok();
                    if downgraded.load(Ordering::Relaxed) {
                        let (new_tx, new_rx) = oneshot::channel();
                        let still_valid = {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.running
                                && st.turn_active
                                && !st.turn_cancelled
                                && st.child_gen == my_gen
                                && st.active_turn_id.as_deref() == Some(expected_turn_id.as_str())
                            {
                                st.pending_permissions.insert(
                                    request_id.clone(),
                                    PendingPermission {
                                        valid_option_ids: valid_option_ids.clone(),
                                        allow_once_option: allow_once_option.clone(),
                                        tool_kind: kind.clone(),
                                        raw_tool_call: tool_call.clone(),
                                        event: event.clone(),
                                        tx: new_tx,
                                    },
                                );
                                true
                            } else {
                                false
                            }
                        };
                        if still_valid {
                            rx = new_rx;
                            continue;
                        }
                    }
                    if sent {
                        self.emit_event(json!({
                            "type": "permission_resolved",
                            "request_id": request_id,
                            "outcome": "selected",
                            "option_id": option_id,
                            "option_name": option_name,
                            "auto_approved": auto_mode_rev.is_some(),
                        }));
                    } else {
                        let _ = self
                            .send_rpc_result_checked(
                                rpc_id,
                                json!({ "outcome": { "outcome": "cancelled" } }),
                                |st| {
                                    if st.child_gen != my_gen {
                                        return Err("stale generation".into());
                                    }
                                    Ok(())
                                },
                            )
                            .await;
                        self.emit_event(json!({
                            "type": "permission_resolved",
                            "request_id": request_id,
                            "outcome": "cancelled",
                        }));
                    }
                    break;
                }
                PermissionDecision::Cancelled => {
                    let _ = self
                        .send_rpc_result_checked(
                            rpc_id,
                            json!({
                                "outcome": {
                                    "outcome": "cancelled",
                                }
                            }),
                            |st| {
                                if st.child_gen != my_gen {
                                    return Err("stale generation".into());
                                }
                                Ok(())
                            },
                        )
                        .await;
                    self.emit_event(json!({
                        "type": "permission_resolved",
                        "request_id": request_id,
                        "outcome": "cancelled",
                    }));
                    break;
                }
            }
        }

        let next = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.running {
                "exited"
            } else if !st.pending_permissions.is_empty() {
                "awaiting_permission"
            } else if st.turn_active {
                "running_tool"
            } else {
                "idle"
            }
        };
        self.set_agent_state(next);
    }
}
