use super::*;

fn extract_rpc_error_detail(err_val: &Value) -> Option<&str> {
    let data = err_val.get("data")?;
    for candidate in [
        data.as_str(),
        data.get("details").and_then(Value::as_str),
        data.get("detail").and_then(Value::as_str),
        data.get("message").and_then(Value::as_str),
        data.pointer("/error/message").and_then(Value::as_str),
        data.get("error").and_then(Value::as_str),
        data.get("reason").and_then(Value::as_str),
    ] {
        if let Some(s) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s);
        }
    }
    None
}

fn redact_rpc_error_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let is_token_byte = |b: u8| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=' | b'~')
    };
    while i < bytes.len() {
        let rest_lower = &lower[i..];
        let rest = &input[i..];
        // 1. Authorization schemes: Bearer <tok> / Basic <tok>
        if let Some(scheme_len) = if rest_lower.starts_with("bearer ") {
            Some(7)
        } else if rest_lower.starts_with("basic ") {
            Some(6)
        } else {
            None
        } {
            out.push_str(&rest[..scheme_len]);
            i += scheme_len;
            while i < bytes.len() && bytes[i] == b' ' {
                out.push(' ');
                i += 1;
            }
            let start = i;
            while i < bytes.len() && is_token_byte(bytes[i]) {
                i += 1;
            }
            if i > start {
                out.push_str("[REDACTED]");
            }
            continue;
        }
        // 2. Query parameters: key=, api_key=, token=, access_token=, secret=
        let prev_delim = i == 0 || matches!(bytes[i - 1], b'?' | b'&' | b' ' | b';' | b'"' | b'\'');
        if prev_delim {
            let mut matched_param = None;
            for p in ["api_key=", "access_token=", "token=", "secret=", "key="] {
                if rest_lower.starts_with(p) {
                    matched_param = Some(p.len());
                    break;
                }
            }
            if let Some(plen) = matched_param {
                out.push_str(&rest[..plen]);
                i += plen;
                let start = i;
                while i < bytes.len() && is_token_byte(bytes[i]) {
                    i += 1;
                }
                if i > start {
                    out.push_str("[REDACTED]");
                }
                continue;
            }
            // 3. Well-known API key prefixes (sk-..., AIza..., ghp_..., gho_..., xoxb-...)
            let key_prefix = ["sk-ant-", "sk-proj-", "sk-", "AIza", "ghp_", "gho_", "xoxb-"]
                .iter()
                .any(|pref| rest.starts_with(pref));
            if key_prefix {
                let mut end = i;
                while end < bytes.len() && is_token_byte(bytes[end]) {
                    end += 1;
                }
                if end - i >= 12 {
                    out.push_str("[REDACTED]");
                    i = end;
                    continue;
                }
            }
        }
        if let Some((_, ch)) = chars.find(|(idx, _)| *idx >= i) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub(in crate::acp) fn format_acp_rpc_error_message(err_val: &Value) -> String {
    let Some(raw_msg) = err_val.get("message").and_then(Value::as_str) else {
        return truncate_str(&redact_rpc_error_secrets(&err_val.to_string()), 512);
    };
    let msg = redact_rpc_error_secrets(raw_msg.trim());
    if msg.is_empty() {
        return truncate_str(&redact_rpc_error_secrets(&err_val.to_string()), 512);
    }
    let Some(raw_detail) = extract_rpc_error_detail(err_val) else {
        return msg;
    };
    let detail_compact = redact_rpc_error_secrets(
        &raw_detail.split_whitespace().collect::<Vec<_>>().join(" "),
    );
    if detail_compact.is_empty()
        || msg
            .to_ascii_lowercase()
            .contains(&detail_compact.to_ascii_lowercase())
    {
        return msg;
    }
    let detail_bounded = truncate_str(&detail_compact, 512);
    format!("{msg}: {detail_bounded}")
}

impl AcpSession {
    async fn send_json_line_checked(
        &self,
        payload: &Value,
        guard_check: impl Fn(&SessionState) -> Result<(), String>,
    ) -> Result<(), String> {
        self.send_json_line(payload, STDIN_WRITE_TIMEOUT, guard_check, |_| {}).await
    }

    pub(in crate::acp) async fn send_json_line(
        &self,
        payload: &Value,
        timeout: Duration,
        guard_check: impl Fn(&SessionState) -> Result<(), String>,
        on_commit: impl Fn(&mut SessionState),
    ) -> Result<(), String> {
        let mut frame = JsonLine::new(payload)?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut guard = tokio::time::timeout_at(deadline, self.stdin.lock())
            .await
            .map_err(|_| "ACP stdin write timed out".to_string())?;
        let Some(stdin) = guard.as_mut() else {
            return Err("ACP agent process is no longer running".into());
        };
        let result = tokio::time::timeout_at(deadline, async {
            loop {
                let done = poll_fn(|cx| {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let complete = frame.json_complete();
                    if !complete && let Err(err) = guard_check(&st) {
                        return Poll::Ready(Err(err));
                    }
                    let result = frame.poll_write(stdin, cx);
                    if !complete && frame.json_complete() {
                        on_commit(&mut st);
                    }
                    result
                }).await?;
                if done {
                    return Ok(());
                }
            }
        }).await.map_err(|_| "ACP stdin write timed out".to_string()).and_then(|result| result);
        if result.is_err() && frame.written > 0 {
            *guard = None;
        }
        result
    }

    pub(in crate::acp) async fn send_rpc_request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let cur_gen = self.state.lock().unwrap_or_else(|e| e.into_inner()).child_gen;
        self.send_rpc_request_checked(method, params, timeout, cur_gen, |_| Ok(()))
            .await
    }

    pub(in crate::acp) async fn send_rpc_request_checked(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
        expected_gen: u64,
        guard_check: impl Fn(&SessionState) -> Result<(), String>,
    ) -> Result<Value, String> {
        self.send_rpc_request_with(method, params, timeout, expected_gen, async |request| {
            self.send_json_line(request, STDIN_WRITE_TIMEOUT, |st| {
                if st.child_gen != expected_gen {
                    return Err("ACP child generation changed".into());
                }
                guard_check(st)
            }, |st| {
                let Some(id) = request["id"].as_u64() else { return };
                let mut pending = self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner());
                let Some(settings) = pending.get_mut(&id).map(|pending| &mut pending.settings) else { return };
                if let Some(field) = settings.field(st.resume_config_options(st.acp_session_id.is_some()), &self.agent_id) {
                    st.child_settings.pending_write = Some((id, field, field.revision(&st.child_settings)));
                }
                match settings {
                    SettingsReply::SetMode { sent_at, .. } => {
                        *sent_at = Some((st.perm_mode_rev, st.child_settings.mode_read_rev));
                    }
                    SettingsReply::SetModel { sent_at, .. } => {
                        *sent_at = Some(st.child_settings.model_read_rev);
                    }
                    _ => {}
                }
            }).await
        })
        .await
    }

    pub(in crate::acp) async fn send_rpc_request_with(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
        expected_gen: u64,
        write: impl AsyncFnOnce(&Value) -> Result<(), String>,
    ) -> Result<Value, String> {
        let id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending_rpc.lock().unwrap_or_else(|e| e.into_inner());
            let settings = match method {
                "session/load" | "session/new" | "session/fork" => SettingsReply::Open,
                "session/set_config_option" => SettingsReply::SetConfig {
                    id: params["configId"].as_str().unwrap_or_default().to_owned(),
                    value: params["value"].as_str().map(str::to_owned),
                },
                "session/set_mode" => SettingsReply::SetMode {
                    mode: params["modeId"].as_str().unwrap_or_default().to_owned(),
                    sent_at: None,
                },
                "session/set_model" => SettingsReply::SetModel {
                    model: params["modelId"].as_str().unwrap_or_default().to_owned(),
                    sent_at: None,
                },
                _ => SettingsReply::Other,
            };
            pending.insert(
                id,
                PendingRpc {
                    child_gen: expected_gen,
                    settings,
                    response: tx,
                },
            );
        }
        struct PendingRpcCleanup<'a> {
            session: &'a AcpSession,
            id: u64,
            expected_gen: u64,
            armed: bool,
        }
        impl Drop for PendingRpcCleanup<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.session
                        .pending_rpc
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&self.id);
                    self.session
                        .invalidate_unanswered_setting(self.id, self.expected_gen);
                }
            }
        }
        let mut cleanup = PendingRpcCleanup {
            session: self,
            id,
            expected_gen,
            armed: true,
        };
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = write(&req).await
        {
            return Err(err);
        }
        let res = if let Some(dur) = timeout {
            match tokio::time::timeout(dur, rx).await {
                Ok(r) => r,
                Err(_) => {
                    return Err(format!("ACP request '{method}' timed out"));
                }
            }
        } else {
            rx.await
        };
        match res {
            Ok(Ok(val)) => {
                cleanup.armed = false;
                Ok(val)
            }
            Ok(Err(err_val)) => {
                cleanup.armed = false;
                if method == "session/load"
                    && err_val.pointer("/data/details").and_then(Value::as_str) == Some("Session not found")
                {
                    return Err(ACP_SESSION_NOT_FOUND.into());
                }
                let msg = format_acp_rpc_error_message(&err_val);
                Err(format!("ACP '{method}' error: {msg}"))
            }
            Err(_) => {
                Err(format!("ACP agent disconnected during '{method}'"))
            }
        }
    }

    fn invalidate_unanswered_setting(&self, id: u64, generation: u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.child_gen != generation {
            return;
        }
        let Some((_, field, observed)) = st.child_settings.pending_write.take_if(|(pending, _, _)| *pending == id) else {
            return;
        };
        self.dispatch_changed.notify_one();
        if field.revision(&st.child_settings) != observed {
            return;
        }
        let live = !st.sleeping && st.acp_session_id.is_some();
        match field {
            SettingField::Permission => {
                st.native_modes_seen = true;
                st.child_settings.permission = NativePermission::Unknown;
                if live {
                    st.sync_current_mode(&self.agent_id);
                    let mode = st.latest_mode.as_deref().unwrap_or("");
                    let event = json!({"type": "mode_update", "mode_id": mode});
                    st.emit_event(event);
                }
            }
            SettingField::Model => {
                st.child_settings.model_read_rev = st.child_settings.model_read_rev.saturating_add(1);
                st.child_settings.model = None;
                if live {
                    st.sync_current_model(None);
                    st.emit_event(json!({"type": "model_update", "model_id": null}));
                }
            }
        }
        if live && let Some(options) = &st.latest_config_options {
            let event = json!({"type": "config_update", "config_options": options});
            st.emit_event(event);
        }
        drop(st);
        if let Err(err) = self.persist_to_disk() {
            tracing::warn!(sid = %self.id, %err, "could not persist unconfirmed ACP settings");
        }
    }

    pub(in crate::acp) async fn send_rpc_result_checked(
        &self,
        id: Value,
        result: Value,
        guard_check: impl Fn(&SessionState) -> Result<(), String>,
    ) -> Result<(), String> {
        self.send_json_line_checked(
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            }),
            guard_check,
        )
        .await
    }

    pub(in crate::acp) async fn send_rpc_error_checked(
        &self,
        id: Value,
        code: i64,
        message: &str,
        guard_check: impl Fn(&SessionState) -> Result<(), String>,
    ) {
        let _ = self
            .send_json_line_checked(
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": code,
                        "message": message,
                    }
                }),
                guard_check,
            )
            .await;
    }

    pub(in crate::acp) async fn apply_model_rpc(
        &self,
        acp_sid: &str,
        child_gen: u64,
        model_id: &str,
    ) -> Result<Value, String> {
        let model_cfg_id = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            model_config_option_id(st.latest_config_options.as_ref()).map(str::to_owned)
        };
        self.apply_model_rpc_with_config(acp_sid, child_gen, model_id, model_cfg_id.as_deref())
            .await
    }

    pub(in crate::acp) async fn apply_model_rpc_with_config(
        &self,
        acp_sid: &str,
        child_gen: u64,
        model_id: &str,
        model_cfg_id: Option<&str>,
    ) -> Result<Value, String> {
        let (reply, config_id) = if let Some(cfg_id) = model_cfg_id {
            match self
                .send_rpc_request_checked(
                    "session/set_config_option",
                    json!({"sessionId": acp_sid, "configId": cfg_id, "value": model_id}),
                    Some(RPC_TIMEOUT),
                    child_gen,
                    |_| Ok(()),
                )
                .await
            {
                Ok(reply) => (reply, Some(cfg_id)),
                Err(_) => {
                    let reply = self
                        .send_rpc_request_checked(
                            "session/set_model",
                            json!({"sessionId": acp_sid, "modelId": model_id}),
                            Some(RPC_TIMEOUT),
                            child_gen,
                            |_| Ok(()),
                        )
                        .await?;
                    (reply, None)
                }
            }
        } else {
            match self
                .send_rpc_request_checked(
                    "session/set_model",
                    json!({"sessionId": acp_sid, "modelId": model_id}),
                    Some(RPC_TIMEOUT),
                    child_gen,
                    |_| Ok(()),
                )
                .await
            {
                Ok(reply) => (reply, None),
                Err(first_err) => {
                    let reply = self
                        .send_rpc_request_checked(
                            "session/set_config_option",
                            json!({"sessionId": acp_sid, "configId": "model", "value": model_id}),
                            Some(RPC_TIMEOUT),
                            child_gen,
                            |_| Ok(()),
                        )
                        .await
                        .map_err(|_| first_err)?;
                    (reply, Some("model"))
                }
            }
        };
        let actual = if let Some(id) = config_id {
            config_option_value(acp_config_options(&reply), id)
                .ok_or_else(|| format!("Agent omitted the current value for model option '{id}'"))?
        } else {
            acp_reported_model(&reply).unwrap_or(model_id)
        };
        if !acp_model_matches(&self.agent_id, model_id, actual) {
            return Err(format!(
                "Agent kept model '{actual}' after switching to '{model_id}'"
            ));
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod rpc_tests {
    use super::*;

    #[test]
    fn format_acp_rpc_error_message_redacts_secrets() {
        let err = json!({
            "message": "upstream auth failed",
            "data": {
                "details": "Authorization: Bearer sk-proj-secret1234567890 on https://api.example.com/v1?api_key=AIzaSySecretKey123456&token=tok_xyz123"
            }
        });
        let formatted = format_acp_rpc_error_message(&err);
        assert!(formatted.contains("Bearer [REDACTED]"), "got: {formatted}");
        assert!(formatted.contains("api_key=[REDACTED]"), "got: {formatted}");
        assert!(formatted.contains("token=[REDACTED]"), "got: {formatted}");
        assert!(!formatted.contains("sk-proj-secret1234567890"), "leaked key: {formatted}");
        assert!(!formatted.contains("AIzaSySecretKey123456"), "leaked api_key: {formatted}");
        assert!(!formatted.contains("tok_xyz123"), "leaked token: {formatted}");
    }
}
