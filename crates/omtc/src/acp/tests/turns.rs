use super::*;

#[test]
fn batch_text_preserves_boundaries_and_sequence() {
    let mut st = SessionState { next_seq: 1, ..Default::default() };
    for _ in 0..100 {
        st.queue_text("agent_thought_chunk", "one".into(), "想".into());
    }
    st.queue_text("agent_message_chunk", "one".into(), "before".into());
    st.emit_event(json!({"type":"tool_call"}));
    st.queue_text("agent_message_chunk", "one".into(), "after".into());
    st.queue_text("agent_message_chunk", "two".into(), "next".into());
    st.flush_text();
    st.flush_text();
    assert_eq!(st.history.len(), 5);
    for (i, (ev, _)) in st.history.iter().enumerate() {
        assert_eq!(ev.seq, (i + 1) as u64);
    }
    assert_eq!(st.history[0].0.event["text"], "想".repeat(100));
    assert_eq!(st.history[1].0.event["text"], "before");
    assert_eq!(st.history[2].0.event["type"], "tool_call");
    assert_eq!(st.history[3].0.event["text"], "after");
    assert_eq!(st.history[4].0.event["turn_id"], "two");
}

#[test]
fn chunk_batch_cannot_extend_deadline_or_overflow_text_budget() {
    let mut st = SessionState { next_seq: 1, ..Default::default() };
    st.queue_text("agent_message_chunk", "t".into(), "a".into());
    let deadline = st.pending_text.as_ref().unwrap().deadline;
    st.queue_text("agent_message_chunk", "t".into(), "b".into());
    assert_eq!(st.pending_text.as_ref().unwrap().deadline, deadline);
    st.pending_text.as_mut().unwrap().deadline = tokio::time::Instant::now();
    st.queue_text("agent_message_chunk", "t".into(), "c".into());
    assert_eq!(st.history[0].0.event["text"], "ab");
    st.queue_text("agent_message_chunk", "t".into(), "x".repeat(8192));
    st.flush_text();
    assert_eq!(st.history[1].0.event["text"], "c");
    assert_eq!(st.history[2].0.event["text"], "x".repeat(8192));
}

#[test]
fn retry_gateway_statuses_only_in_error_context() {
    for code in [500, 502, 503, 504, 520, 521, 522, 523, 524, 529] {
        for text in [format!("HTTP {code}"), format!("Status: {code} Error"),
                     format!("ACP error: {code}"), format!("HTTP/2 {code}")] {
            assert_eq!(classify_transient_turn_error(&text), Some("upstream_5xx"), "{text}");
        }
    }
    assert_eq!(classify_transient_turn_error("HTTP 408."), Some("transport_transient"));
    assert_eq!(classify_transient_turn_error("received 429"), Some("rate_limit_or_overloaded"));
    assert_eq!(classify_transient_turn_error("received 403: timeout"), None);
    for text in ["HTTP 525 server_error", "HTTP 526 timeout", "HTTP 501 server_error",
                 "HTTP 413 timeout", "Error 520: context_length_exceeded",
                 "Error 520: insufficient_quota", "Error 520: cancelled",
                 "Error 520: invalid api key", "Error 5200", "request id 520",
                 "used 520 tokens", "status: 520-abc"] {
        assert_eq!(classify_transient_turn_error(text), None, "{text}");
    }
}

#[test]
fn classify_transient_turn_error_separates_retryable_and_permanent() {
    assert_eq!(classify_transient_turn_error(
        "ACP 'session/prompt' error: Internal error: There's an issue with the selected model (opus-5.6). It may not exist or you may not have access to it."
    ), None);
    assert_eq!(
        classify_transient_turn_error("⚠ NOT_FOUND (code 404): Requested entity was not found."),
        Some("not_found_404")
    );
    assert_eq!(
        classify_transient_turn_error("ACP 'session/prompt' error: 503 Service Unavailable"),
        Some("upstream_5xx")
    );
    assert_eq!(
        classify_transient_turn_error("RESOURCE_EXHAUSTED (code 429): rate limit exceeded"),
        Some("rate_limit_or_overloaded")
    );
    assert_eq!(
        classify_transient_turn_error("transport error: connection reset by peer"),
        Some("transport_transient")
    );
    assert_eq!(classify_transient_turn_error("401 Unauthorized: invalid api key"), None);
    assert_eq!(
        classify_transient_turn_error(
            "ACP 'session/prompt' error: Internal error: Failed to authenticate: OAuth session expired and could not be refreshed"
        ),
        None
    );
    assert_eq!(
        classify_transient_turn_error("ACP 'session/prompt' error: Internal error: token expired and could not be refreshed"),
        None
    );
    assert_eq!(classify_transient_turn_error("403 PERMISSION_DENIED"), None);
    assert_eq!(classify_transient_turn_error("context_length_exceeded"), None);
    assert_eq!(classify_transient_turn_error("__omt_turn_cancelled__"), None);
    assert_eq!(classify_transient_turn_error("insufficient_quota: billing required"), None);
    // Hard account/window quota stops across Claude, Codex, Gemini/Antigravity, Qoder, OpenCode.
    for hard_limit in [
        "ACP 'session/prompt' error: Internal error: You've hit your 5-hour limit · resets 1:50pm (America/Los_Angeles)",
        "You've hit your weekly limit · resets Monday",
        "You've reached your usage limit. Upgrade to Pro or try again at 3:00 PM.",
        "RESOURCE_EXHAUSTED (code 429): You have exhausted your capacity on this model. Your quota will reset after 4h.",
        "HTTP 429: You exceeded your current quota, please check your plan and billing details.",
        "Error: daily quota exceeded for model gemini-2.5-pro",
        "Error 500: out of credits — please top up your account",
        "Internal error: 账户余额不足，请充值后重试",
        "ACP 'session/prompt' error: 已达到限额，请稍后再试",
    ] {
        assert_eq!(
            classify_transient_turn_error(hard_limit),
            None,
            "hard quota limit must never auto-retry: {hard_limit}"
        );
    }
}

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_rename_preserves_omt_name_for_codex_without_supported_rpc_or_command() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_codex_no_rename.py");
        let log_file = dir.path().join("codex.log");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys
log_path = os.environ["ACP_LOG"]
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    with open(log_path, "a") as fh:
        fh.write(f"{method}\n")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s-codex-1"}})
    elif method in ("session/set_title", "_session/rename"):
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
    elif method == "session/prompt":
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        )
        .unwrap();
        let cwd_str = dir.path().to_string_lossy().into_owned();
        let mgr = Arc::new(AcpManager::new(None));
        let mut desc = python_agent("codex", "Codex", &script);
        desc.env
            .insert("ACP_LOG".into(), log_file.to_string_lossy().into_owned());
        let (sess, tx, _rx) = spawn_test_acp_ready(&mgr, "codex-pin", &cwd_str, desc).await;
        wait_test_acp_idle(&sess).await;

        sess.handle_viewer_command(
            ViewerCommand::RenameSession {
                name: "Pinned Codex Title".into(),
            },
            &tx,
        )
        .await;

        let log = std::fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("session/set_title"), "log: {log}");
        assert!(log.contains("_session/rename"), "log: {log}");
        assert!(
            !log.contains("session/prompt"),
            "codex without advertised /rename must not send prompt turn: {log}"
        );
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.synced_session_name.as_deref(), Some("Pinned Codex Title"));
            assert!(st.omt_name_pinned);
        }
        // Stale session_info_update from agent must NOT clobber pinned OMT name.
        sess.handle_session_update(
            json!({
                "update": {
                    "sessionUpdate": "session_info_update",
                    "title": "Stale Agent Title"
                }
            }),
            1,
        );
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.synced_session_name.as_deref(), Some("Pinned Codex Title"));
        }
        sess.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_auto_retry_recovers_inline_404_and_rpc_503_with_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_retry_agent.py");
        let prompts_log = dir.path().join("prompts.log");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys
mode = os.environ["RETRY_MODE"]
log_path = os.environ["PROMPTS_LOG"]
attempt = 0
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s-retry-1"}})
    elif method == "session/prompt":
        attempt += 1
        blocks = msg.get("params", {}).get("prompt", [])
        text = blocks[0].get("text", "") if blocks else ""
        with open(log_path, "a") as fh:
            fh.write(f"{attempt}:{text}\n")
        if mode in ("inline_520_then_ok", "inline_404_then_ok"):
            if attempt == 1:
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-retry-1", "update": {"sessionUpdate": "tool_call", "toolCallId": "tc-1", "title": "Read file", "kind": "read", "status": "completed"}}})
                warning = '⚠ agent executor error: generating and executing: Error 520, Message: {"error":"Provider rejected Gemini bridge request"}, Status: 520 Error, Details: []' if mode == "inline_520_then_ok" else "⚠ NOT_FOUND (code 404): Requested entity was not found."
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-retry-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": warning}}}})
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
            else:
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-retry-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Recovered cleanly!"}}}})
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif mode == "rpc_503_then_ok":
            if attempt == 1:
                send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32000, "message": "503 Service Unavailable"}})
            else:
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-retry-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"Got:{text}"}}}})
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif mode == "inline_400":
            warning = "⚠ agent executor error: generating and executing: Error 400, Message: Provider returned upstream_error without a specific cause, Status: INVALID_ARGUMENT, Details: []"
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-retry-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": warning}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif mode == "permanent_401":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32000, "message": "401 Unauthorized: invalid api key"}})
        elif mode == "exhaust_404":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-retry-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "\n⚠ NOT_FOUND (code 404): Requested entity was not found.\n"}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        )
        .unwrap();

        // Fast deterministic backoff for tests (25ms -> 50ms -> 100ms).
        unsafe { std::env::set_var("OMTC_ACP_RETRY_BASE_MS", "25") };
        let cwd_str = dir.path().to_string_lossy().into_owned();
        let mgr = Arc::new(AcpManager::new(None));

        let mut desc = python_agent("antigravity", "Antigravity", &script);
        desc.env.insert("RETRY_MODE".into(), "inline_400".into());
        desc.env.insert("PROMPTS_LOG".into(), dir.path().join("400.log").display().to_string());
        let (sess, _tx, mut rx) = spawn_test_acp_ready(&mgr, "inline_400", &cwd_str, desc).await;
        sess.submit_prompt("work".into(), vec![], None, None).await;
        loop {
            let ev = recv_event(&mut rx).await;
            assert_ne!(ev["event"]["type"], "turn_done");
            if ev["event"]["type"] == "turn_error" {
                assert!(ev["event"]["message"].as_str().unwrap().contains("upstream_error"));
                break;
            }
        }
        assert!(sess.state.lock().unwrap().auto_retry_status.is_none());
        sess.kill().await;

        for mode in ["inline_404_then_ok", "inline_520_then_ok"] {
            // Case 1: Antigravity-style inline errors after tool_call auto-continues.
            let log1 = dir.path().join(format!("{mode}.log"));
            let mut d1 = python_agent("antigravity", "Antigravity", &script);
            d1.env.insert("RETRY_MODE".into(), mode.into());
            d1.env.insert("PROMPTS_LOG".into(), log1.to_string_lossy().into_owned());
            let (s1, tx1, _rx1) = spawn_test_acp_ready(&mgr, mode, &cwd_str, d1).await;
            wait_test_acp_idle(&s1).await;
            s1.handle_viewer_command(
                ViewerCommand::Prompt {
                    text: "Fix the bug".into(),
                    attachments: Vec::new(),
                    delivery: None,
                    client_req_id: None,
                },
                &tx1,
            )
            .await;
            for _ in 0..80 {
                let done = s1.state.lock().unwrap().history.iter().any(|(ev, _)| {
                    ev.event["type"] == "agent_message_chunk"
                        && ev.event["text"].as_str().unwrap_or("").contains("Recovered cleanly!")
                });
                if done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let logged1 = std::fs::read_to_string(&log1).unwrap_or_default();
            assert!(logged1.contains("1:Fix the bug"), "log1: {logged1}");
            assert!(
                logged1.contains("2:Continue from where you left off"),
                "mid-turn {mode} must auto-continue: {logged1}"
            );
            assert!(
                s1.state.lock().unwrap().history.iter().any(|(ev, _)| {
                    ev.event["type"] == "system_notice"
                        && ev.event["text"].as_str().unwrap_or("").contains("automatically retrying")
                }),
                "must emit system_notice before retrying"
            );
            s1.kill().await;
        }

        // Case 2: Pre-progress RPC 503 retries the original prompt text.
        let log2 = dir.path().join("p2.log");
        let mut d2 = python_agent("claude", "Claude", &script);
        d2.env.insert("RETRY_MODE".into(), "rpc_503_then_ok".into());
        d2.env.insert("PROMPTS_LOG".into(), log2.to_string_lossy().into_owned());
        let (s2, tx2, _rx2) = spawn_test_acp_ready(&mgr, "retry-rpc-503", &cwd_str, d2).await;
        wait_test_acp_idle(&s2).await;
        s2.handle_viewer_command(
            ViewerCommand::Prompt {
                text: "Original task".into(),
                attachments: Vec::new(),
                delivery: None,
                client_req_id: None,
            },
            &tx2,
        )
        .await;
        for _ in 0..80 {
            let done = s2.state.lock().unwrap().history.iter().any(|(ev, _)| {
                ev.event["type"] == "agent_message_chunk"
                    && ev.event["text"].as_str().unwrap_or("").contains("Got:Original task")
            });
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let logged2 = std::fs::read_to_string(&log2).unwrap_or_default();
        assert!(logged2.contains("1:Original task"), "log2: {logged2}");
        assert!(
            logged2.contains("2:Original task"),
            "pre-progress RPC 503 must retry original prompt: {logged2}"
        );
        s2.kill().await;

        // Case 3: Permanent 401 never retries.
        let log3 = dir.path().join("p3.log");
        let mut d3 = python_agent("claude", "Claude", &script);
        d3.env.insert("RETRY_MODE".into(), "permanent_401".into());
        d3.env.insert("PROMPTS_LOG".into(), log3.to_string_lossy().into_owned());
        let (s3, tx3, _rx3) = spawn_test_acp_ready(&mgr, "retry-perm-401", &cwd_str, d3).await;
        wait_test_acp_idle(&s3).await;
        s3.handle_viewer_command(
            ViewerCommand::Prompt {
                text: "Auth check".into(),
                attachments: Vec::new(),
                delivery: None,
                client_req_id: None,
            },
            &tx3,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(160)).await;
        let logged3 = std::fs::read_to_string(&log3).unwrap_or_default();
        assert_eq!(logged3.lines().count(), 1, "permanent 401 must not retry: {logged3}");
        s3.kill().await;

        // Case 4: Per-session retry limit override (`Some(3)`) stops after 3 retries (4 prompts total).
        let mut d4 = python_agent("antigravity", "Antigravity", &script);
        d4.env.insert("RETRY_MODE".into(), "exhaust_404".into());
        d4.env.insert("PROMPTS_LOG".into(), prompts_log.to_string_lossy().into_owned());
        let (s4, tx4, _rx4) = spawn_test_acp_ready(&mgr, "retry-exhaust-404", &cwd_str, d4).await;
        wait_test_acp_idle(&s4).await;
        s4.handle_viewer_command(
            ViewerCommand::SetAutoRetryLimit { limit: Some(3) },
            &tx4,
        )
        .await;
        s4.handle_viewer_command(
            ViewerCommand::Prompt {
                text: "Always 404".into(),
                attachments: Vec::new(),
                delivery: None,
                client_req_id: None,
            },
            &tx4,
        )
        .await;
        for _ in 0..100 {
            let exhausted = s4.state.lock().unwrap().history.iter().any(|(ev, _)| {
                ev.event["type"] == "system_notice"
                    && ev.event["text"].as_str().unwrap_or("").contains("Auto-retry exhausted")
            });
            if exhausted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        let logged4 = std::fs::read_to_string(&prompts_log).unwrap_or_default();
        assert_eq!(
            logged4.lines().count(),
            4,
            "1 initial + 3 retries = 4 prompts total: {logged4}"
        );
        s4.kill().await;

        // Verify 5-minute backoff ceiling when env override is absent.
        unsafe { std::env::remove_var("OMTC_ACP_RETRY_BASE_MS") };
        assert_eq!(acp_auto_retry_delay(1), Duration::from_secs(2));
        assert_eq!(acp_auto_retry_delay(7), Duration::from_secs(150));
        assert_eq!(acp_auto_retry_delay(8), Duration::from_secs(300));
        assert_eq!(acp_auto_retry_delay(25), Duration::from_secs(300));
    }

    #[tokio::test]
    async fn steering_reply_after_primary_is_accounted_for_once() {
        for outcome in ["injected", "promptRequired", "failed"] {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("late.py");
            let source = r#"
import json, sys, time
def reply(i, **result):
    print(json.dumps(dict(jsonrpc="2.0", id=i, result=result)), flush=True)
for line in sys.stdin:
    m = json.loads(line)
    op, i = m.get("method"), m.get("id")
    if op == "initialize":
        reply(i, protocolVersion=1, agentCapabilities={}, _meta=dict(steering=dict(supported=True)))
    elif op == "session/new":
        reply(i, sessionId="live")
    elif op == "session/prompt":
        if m["params"]["prompt"][0]["text"] == "main": main=i
        else:
            with open("sent", "a") as f: f.write("+")
            reply(i, stopReason="end_turn")
    elif op == "_session/steering":
        reply(main, stopReason="end_turn")
        time.sleep(.08)
        reply(i, outcome="OUTCOME")
"#;
            std::fs::write(&script, source.replace("OUTCOME", outcome)).unwrap();
            let mgr = Arc::new(AcpManager::new(None));
            let desc = python_agent("codex", "codex", &script);
            let (sess, _tx, _rx) = spawn_test_acp_ready(&mgr, "late", dir.path().to_str().unwrap(), desc).await;
            wait_test_acp_idle(&sess).await;
            sess.submit_prompt("main".into(), vec![], None, None).await;
            for _ in 0..100 {
                if sess.state.lock().unwrap().prompt_dispatch.is_none() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            sess.submit_prompt("extra".into(), vec![], Some("steer"), None).await;
            for _ in 0..150 {
                let ready = {
                    let st = sess.state.lock().unwrap();
                    !st.turn_active && st.next_waiting_prompt().is_none()
                };
                if ready { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let sent = std::fs::read_to_string(dir.path().join("sent")).unwrap_or_default();
            assert_eq!(sent, if outcome == "promptRequired" { "+" } else { "" });
            {
                let st = sess.state.lock().unwrap();
                assert!(!st.turn_active);
                let users = st.history.iter().filter(|(e, _)| e.event["type"] == "user_message"
                    && e.event["text"] == "extra").count();
                assert_eq!(users, usize::from(outcome != "failed"));
                assert_eq!(st.queued_prompts.len(), usize::from(outcome == "failed"));
                assert!(st.queued_prompts.iter().all(|v| v.delivery_unknown));
            }
            sess.kill().await;
        }
    }

    #[tokio::test]
    async fn insert_preserves_running_turn_and_background_work() {
        for agent in ["antigravity", "codex", "pi", "claude", "opencode", "qoder"] {
            let extension = matches!(agent, "codex" | "pi");
            let immediate = extension || matches!(agent, "antigravity" | "qoder");
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("steer.py");
            let log = dir.path().join("log");
            let source = r#"
import json, sys
def reply(i, result):
    print(json.dumps(dict(jsonrpc="2.0", id=i, result=result)), flush=True)
for line in sys.stdin:
    m = json.loads(line)
    op, i = m.get("method"), m.get("id")
    if op == "initialize":
        reply(i, dict(protocolVersion=1, agentCapabilities={}, _meta=dict(steering=dict(supported=EXTENSION))))
    elif op == "session/new":
        reply(i, dict(sessionId="live"))
    elif op in ("session/prompt", "_session/steering"):
        if op == "_session/steering":
            assert EXTENSION and m["params"]["_meta"]["steering"]["idleBehavior"] == "promptRequired"
        assert m["params"]["sessionId"] == "live"
        text = m["params"]["prompt"][0]["text"]
        with open("log","a", newline="") as f: f.write(text+"|")
        if text == "main": main = i
        elif EXTENSION:
            assert op == "_session/steering"
            reply(i, dict(outcome="injected"))
        else: reply(i, dict(stopReason="end_turn"))
    elif op == "session/cancel":
        with open("log","a") as f: f.write("CANCEL|")
        reply(main, dict(stopReason="cancelled"))
"#;
            std::fs::write(&script, source.replace("EXTENSION", if extension { "True" } else { "False" })).unwrap();
            let mgr = Arc::new(AcpManager::new(None));
            let desc = python_agent(agent, agent, &script);
            let (sess, _tx, _rx) = spawn_test_acp_ready(&mgr, "steer", dir.path().to_str().unwrap(), desc).await;
            wait_test_acp_idle(&sess).await;
            let wait_log = |expected: &'static str| {
                let path = log.clone();
                async move {
                    for _ in 0..150 {
                        if std::fs::read_to_string(&path).unwrap_or_default() == expected { return }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    assert_eq!(std::fs::read_to_string(path).unwrap_or_default(), expected);
                }
            };
            sess.submit_prompt("main".into(), vec![], None, None).await;
            wait_log("main|").await;
            let original = sess.state.lock().unwrap().active_turn_id.clone().unwrap();
            sess.submit_prompt("first".into(), vec![], Some("queue"), None).await;
            let id = sess.state.lock().unwrap().next_waiting_prompt().unwrap().queue_id.clone();
            sess.promote_queued_prompt(&id, false).await;
            if immediate {
                wait_log("main|first|").await;
                sess.submit_prompt("a".into(), vec![], None, None).await;
                sess.submit_prompt("b".into(), vec![], None, None).await;
                sess.promote_all_queued_prompts().await;
                wait_log("main|first|a\n\nb|").await;
                sess.submit_prompt("last".into(), vec![], Some("steer"), None).await;
                wait_log("main|first|a\n\nb|last|").await;
            } else {
                assert_eq!(sess.state.lock().unwrap().next_waiting_prompt().unwrap().text, "first");
            }
            {
                let st = sess.state.lock().unwrap();
                assert!(st.turn_active && !st.turn_cancelled);
                assert_eq!(st.active_turn_id.as_ref(), Some(&original));
            }
            if immediate {
                assert!(sess.state.lock().unwrap().queue_update()["interrupt"].is_null());
                sess.cancel_turn_target(None).await;
            } else {
                let offer = sess.state.lock().unwrap().queue_update()["interrupt"].clone();
                assert_eq!(offer["queue_id"], id);
                assert_eq!(offer["turn_id"], original);
                let generation = offer["child_gen"].as_u64().unwrap();
                for (gen_id, turn, queue) in [
                    (generation + 1, original.as_str(), id.as_str()),
                    (generation, "previous", id.as_str()),
                    (generation, original.as_str(), "other"),
                ] {
                    sess.cancel_active_turn(gen_id, turn.into(), Some(queue)).await;
                    assert!(!sess.state.lock().unwrap().turn_cancelled);
                }
                sess.handle_viewer_command(ViewerCommand::InterruptQueued {
                    queue_id: id, turn_id: original, child_gen: generation,
                }, &_tx).await;
            }
            wait_log(if immediate { "main|first|a\n\nb|last|CANCEL|" } else { "main|CANCEL|first|" }).await;
            sess.kill().await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_promote_all_queued_and_codex_edit_last_message_rewind() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_codex_rewind_and_queue.py");
        let log_path = dir.path().join("events.log");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys
log_path = os.environ["ACP_EVENTS_LOG"]
turn_n = 0
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s-cx-1"}})
    elif method == "_session/rewind":
        with open(log_path, "a") as fh:
            fh.write(f"rewind:{params.get('cursorId')}\n")
        send({"jsonrpc": "2.0", "id": mid, "result": {"rewound": True}})
    elif method == "session/prompt":
        turn_n += 1
        blocks = params.get("prompt") or []
        text = blocks[0].get("text", "") if blocks else ""
        with open(log_path, "a") as fh:
            fh.write(f"prompt:{turn_n}:{text}\n")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-cx-1", "update": {"sessionUpdate": "cursor_update", "cursorId": f"before:turn-{turn_n}", "capabilities": {"fork": {}, "rewind": {}}}}})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-cx-1", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"reply:{text}"}}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        )
        .unwrap();
        let cwd_str = dir.path().to_string_lossy().into_owned();
        let mgr = Arc::new(AcpManager::new(None));
        let mut desc = python_agent("codex", "Codex", &script);
        desc.env
            .insert("ACP_EVENTS_LOG".into(), log_path.to_string_lossy().into_owned());
        let (sess, tx, _rx) = spawn_test_acp_ready(&mgr, "codex-rewind-1", &cwd_str, desc).await;
        wait_test_acp_idle(&sess).await;

        // 1. Send initial prompt and verify rewind cursor was captured.
        sess.handle_viewer_command(
            ViewerCommand::Prompt {
                text: "Wrong message".into(),
                attachments: Vec::new(),
                delivery: None,
                client_req_id: None,
            },
            &tx,
        )
        .await;
        for _ in 0..50 {
            let ready = {
                let st = sess.state.lock().unwrap();
                st.agent_state == "idle" && st.last_rewind_cursor_id.as_deref() == Some("before:turn-1")
            };
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(sess.state.lock().unwrap().can_edit_last_message());

        // 2. Edit last message: rewinds `before:turn-1`, emits `turn_rewound`, and sends corrected text.
        sess.handle_viewer_command(
            ViewerCommand::EditLastMessage {
                text: "Corrected message".into(),
                attachments: Vec::new(),
                client_req_id: Some("edit-req-1".into()),
                confirm_fork: false,
            },
            &tx,
        )
        .await;
        for _ in 0..50 {
            let done = sess.state.lock().unwrap().history.iter().any(|(ev, _)| {
                ev.event["type"] == "agent_message_chunk"
                    && ev.event["text"].as_str().unwrap_or("").contains("reply:Corrected message")
            });
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let logged = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(logged.contains("rewind:before:turn-1"), "log: {logged}");
        assert!(logged.contains("prompt:2:Corrected message"), "log: {logged}");
        assert!(
            sess.state.lock().unwrap().history.iter().any(|(ev, _)| ev.event["type"] == "turn_rewound"),
            "must emit turn_rewound event"
        );

        // 3. Test PromoteAllQueued merges multiple queued messages into one prompt.
        {
            sess.commit_queue_mutation(false, |_, queue| {
                for (idx, txt) in ["First part", "Second part", "Third part"].into_iter().enumerate() {
                    queue.push_back(QueuedPrompt {
                        queue_id: format!("q-merge-{idx}"),
                        text: txt.into(),
                        attachments: Vec::new(),
                        created_at_ms: now_ms(),
                        provider_id: None,
                        provider_bound: true,
                        client_req_id: None,
                        merged_client_req_ids: Vec::new(),
                        delivery_unknown: false,
                        continuation: false,
                        auto_retry_attempt: 0,
                        goal_rev: None,
                    });
                }
                Ok(Some(()))
            })
            .unwrap();
        }
        sess.handle_viewer_command(ViewerCommand::PromoteAllQueued, &tx)
            .await;
        for _ in 0..50 {
            let done = sess.state.lock().unwrap().history.iter().any(|(ev, _)| {
                ev.event["type"] == "agent_message_chunk"
                    && ev.event["text"]
                        .as_str()
                        .unwrap_or("")
                        .contains("reply:First part\n\nSecond part\n\nThird part")
            });
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let logged2 = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            logged2.contains("First part\n\nSecond part\n\nThird part"),
            "PromoteAllQueued must merge queued messages in FIFO order: {logged2}"
        );
        sess.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_user_set_initial_name_notifies_agent_and_blocks_auto_rename() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_str = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let log_custom = dir.path().join("custom.log");
        let log_codex = dir.path().join("codex.log");
        let log_auto = dir.path().join("auto.log");
        let script = dir.path().join("init_name_agent.py");
        let py = r#"import json, os, sys

log_path = os.environ["INIT_NAME_LOG"]
mode = os.environ["INIT_NAME_MODE"]

def log(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentInfo": {"name": "InitNameTest", "version": "1.0.0"}, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s-init-1"}})
    elif method == "session/set_title":
        log({"method": method, "title": params.get("title")})
        if mode == "codex_fallback":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "_session/rename":
        log({"method": method, "title": params.get("title")})
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        text = "".join(b.get("text", "") for b in (params.get("prompt") or []) if isinstance(b, dict))
        log({"method": method, "text": text})
        if text.startswith("/rename "):
            new_title = text[len("/rename "):].strip()
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-init-1", "update": {"sessionUpdate": "session_info_update", "title": new_title}}})
        else:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-init-1", "update": {"sessionUpdate": "session_info_update", "title": "Auto Generated Title"}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;
        std::fs::write(&script, py).unwrap();
        let mgr = Arc::new(AcpManager::new(None));

        // 1. User-edited initial name -> sends session/set_title on init & blocks auto-title overwrite,
        //    but explicit `/rename` in chat unpins and allows update.
        let desc = AcpAgentDescriptor {
            id: "qoder".into(),
            name: "Qoder".into(),
            command: "python3".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: HashMap::from([
                ("INIT_NAME_LOG".into(), log_custom.to_string_lossy().into_owned()),
                ("INIT_NAME_MODE".into(), "set_title".into()),
            ]),
            available: true,
            source: "test".into(),
            install_hint: String::new(),
        };
        let (tx, mut rx) = mpsc::channel(64);
        let (sess, _) = mgr
            .create_session_with_descriptor_checked_with_model(
                "init-name-custom".into(),
                "My Custom Task".into(),
                cwd_str.clone(),
                desc,
                "hello world".into(),
                AcpPermissionMode::Ask,
                None,
                None,
                None,
                true,
                HashMap::new(),
                Some((tx.clone(), 0)),
                0,
                0,
            )
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let _ = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await;
            if sess
                .state
                .lock()
                .unwrap()
                .history
                .iter()
                .any(|(ev, _)| ev.event["type"] == "turn_done")
            {
                break;
            }
        }
        let logged_custom = std::fs::read_to_string(&log_custom).unwrap_or_default();
        assert!(
            logged_custom.contains("\"session/set_title\"") && logged_custom.contains("My Custom Task"),
            "must notify agent via session/set_title on init: {logged_custom}"
        );
        let set_title_pos = logged_custom.find("session/set_title").unwrap();
        let prompt_pos = logged_custom.find("session/prompt").unwrap();
        assert!(
            set_title_pos < prompt_pos,
            "session/set_title must run before initial prompt: {logged_custom}"
        );
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.synced_session_name.as_deref(), Some("My Custom Task"));
            assert!(st.omt_name_pinned);
        }

        // Explicit `/rename` in chat releases the initial pin so the agent's update applies.
        sess.submit_prompt("/rename User Renamed Later".into(), Vec::new(), None, None)
            .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if sess.state.lock().unwrap().synced_session_name.as_deref()
                == Some("User Renamed Later")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            sess.state.lock().unwrap().synced_session_name.as_deref(),
            Some("User Renamed Later")
        );
        sess.kill().await;

        // 2. Codex fallback: session/set_title -32601 -> _session/rename RPC on init.
        let desc_codex = AcpAgentDescriptor {
            id: "codex".into(),
            name: "Codex".into(),
            command: "python3".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: HashMap::from([
                ("INIT_NAME_LOG".into(), log_codex.to_string_lossy().into_owned()),
                ("INIT_NAME_MODE".into(), "codex_fallback".into()),
            ]),
            available: true,
            source: "test".into(),
            install_hint: String::new(),
        };
        let (tx_c, mut rx_c) = mpsc::channel(64);
        let (sess_c, _) = mgr
            .create_session_with_descriptor_checked_with_model(
                "init-name-codex".into(),
                "Codex Named Init".into(),
                cwd_str.clone(),
                desc_codex,
                String::new(),
                AcpPermissionMode::Ask,
                None,
                None,
                None,
                true,
                HashMap::new(),
                Some((tx_c, 0)),
                0,
                0,
            )
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let _ = tokio::time::timeout(Duration::from_millis(50), rx_c.recv()).await;
            if std::fs::read_to_string(&log_codex)
                .unwrap_or_default()
                .contains("_session/rename")
            {
                break;
            }
        }
        let logged_codex = std::fs::read_to_string(&log_codex).unwrap_or_default();
        assert!(
            logged_codex.contains("\"_session/rename\"") && logged_codex.contains("Codex Named Init"),
            "codex must fall back to _session/rename on init: {logged_codex}"
        );
        sess_c.kill().await;

        // 3. Auto-generated name (user_set_name=false) -> does NOT call session/set_title and allows auto-title.
        let desc_auto = AcpAgentDescriptor {
            id: "qoder".into(),
            name: "Qoder".into(),
            command: "python3".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: HashMap::from([
                ("INIT_NAME_LOG".into(), log_auto.to_string_lossy().into_owned()),
                ("INIT_NAME_MODE".into(), "set_title".into()),
            ]),
            available: true,
            source: "test".into(),
            install_hint: String::new(),
        };
        let (tx_a, mut rx_a) = mpsc::channel(64);
        let (sess_a, _) = mgr
            .create_session_with_descriptor_checked_with_model(
                "init-name-auto".into(),
                "my-project".into(),
                cwd_str,
                desc_auto,
                "hello".into(),
                AcpPermissionMode::Ask,
                None,
                None,
                None,
                false,
                HashMap::new(),
                Some((tx_a, 0)),
                0,
                0,
            )
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let _ = tokio::time::timeout(Duration::from_millis(20), rx_a.recv()).await;
            if sess_a
                .state
                .lock()
                .unwrap()
                .history
                .iter()
                .any(|(ev, _)| ev.event["type"] == "turn_done")
            {
                break;
            }
        }
        let logged_auto = std::fs::read_to_string(&log_auto).unwrap_or_default();
        assert!(
            !logged_auto.contains("session/set_title"),
            "auto-generated name must not send session/set_title: {logged_auto}"
        );
        assert_eq!(
            sess_a.state.lock().unwrap().synced_session_name.as_deref(),
            Some("Auto Generated Title")
        );
        sess_a.kill().await;
    }

#[tokio::test]
async fn session_list_inflight_guard_cleans_up_on_cancel_and_preserves_force_refresh_entry() {
    let unique = format!(
        "cancel-test-agent-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let key = session_list_cache_key(&unique, None, None);

    // 1. Cancelling an in-flight fetch via drop must remove the INFLIGHT entry so
    //    the next caller runs cleanly instead of hanging forever on a leaked Sender.
    let started = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(tokio::sync::Notify::new());
    let started_a = started.clone();
    let gate_a = gate.clone();
    let agent_a = unique.clone();
    let agent_a_out = unique.clone();
    let handle = tokio::spawn(async move {
        list_agent_sessions_ephemeral_cached_with(
            &agent_a,
            None,
            None,
            false,
            Duration::from_secs(2),
            move || async move {
                started_a.notify_one();
                gate_a.notified().await;
                Ok(AcpSessionListPage {
                    agent_id: agent_a_out,
                    sessions: Vec::new(),
                    next_cursor: None,
                    supports_list: true,
                    supports_load: true,
                    supports_fork: false,
                })
            },
        )
        .await
    });
    started.notified().await;
    {
        let guard = session_list_inflight_store().lock().unwrap();
        assert!(guard.contains_key(&key));
    }
    handle.abort();
    let _ = handle.await;
    {
        let guard = session_list_inflight_store().lock().unwrap();
        assert!(
            !guard.contains_key(&key),
            "cancelled fetch must drop its INFLIGHT entry"
        );
    }

    // Subsequent request must not hang and must succeed promptly.
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        list_agent_sessions_ephemeral_cached_with(
            &unique,
            None,
            None,
            false,
            Duration::from_secs(1),
            || async {
                Ok(AcpSessionListPage {
                    agent_id: unique.clone(),
                    sessions: vec![AcpHistoricalSessionInfo {
                        session_id: "s-recovered".into(),
                        cwd: "/tmp".into(),
                        title: "Recovered".into(),
                        updated_at: String::new(),
                    }],
                    next_cursor: None,
                    supports_list: true,
                    supports_load: true,
                    supports_fork: false,
                })
            },
        ),
    )
    .await
    .expect("follow-up fetch must not hang")
    .unwrap();
    assert_eq!(res.sessions.len(), 1);
    assert_eq!(res.sessions[0].session_id, "s-recovered");

    // 2. If force_refresh replaces an existing key, cancelling the older task must NOT
    //    remove the newer task's INFLIGHT entry.
    let unique2 = format!("{unique}-force");
    let key2 = session_list_cache_key(&unique2, None, None);
    let s1 = Arc::new(tokio::sync::Notify::new());
    let g1 = Arc::new(tokio::sync::Notify::new());
    let s2 = Arc::new(tokio::sync::Notify::new());
    let g2 = Arc::new(tokio::sync::Notify::new());

    let s1_c = s1.clone();
    let g1_c = g1.clone();
    let u2_a = unique2.clone();
    let h1 = tokio::spawn(async move {
        list_agent_sessions_ephemeral_cached_with(
            &u2_a,
            None,
            None,
            false,
            Duration::from_secs(2),
            move || async move {
                s1_c.notify_one();
                g1_c.notified().await;
                Err("stale".into())
            },
        )
        .await
    });
    s1.notified().await;

    let s2_c = s2.clone();
    let g2_c = g2.clone();
    let u2_b = unique2.clone();
    let u2_b_out = unique2.clone();
    let h2 = tokio::spawn(async move {
        list_agent_sessions_ephemeral_cached_with(
            &u2_b,
            None,
            None,
            true,
            Duration::from_secs(2),
            move || async move {
                s2_c.notify_one();
                g2_c.notified().await;
                Ok(AcpSessionListPage {
                    agent_id: u2_b_out,
                    sessions: Vec::new(),
                    next_cursor: None,
                    supports_list: true,
                    supports_load: true,
                    supports_fork: false,
                })
            },
        )
        .await
    });
    s2.notified().await;

    h1.abort();
    let _ = h1.await;
    {
        let guard = session_list_inflight_store().lock().unwrap();
        assert!(
            guard.contains_key(&key2),
            "dropping superseded task must not remove force_refresh entry"
        );
    }
    g2.notify_one();
    assert!(h2.await.unwrap().is_ok());
    {
        let guard = session_list_inflight_store().lock().unwrap();
        assert!(!guard.contains_key(&key2));
    }
    {
        let mut cache = session_list_cache_store().lock().unwrap();
        cache.remove(&key);
        cache.remove(&key2);
    }
}

#[test]
fn exited_session_allows_load_session_revival_and_rolls_back_cleanly() {
    let mut st = SessionState {
        cwd: "/tmp".into(),
        acp_session_id: Some("old-sid".into()),
        running: false,
        sleeping: false,
        exit_emitted: true,
        exit_code: Some(137),
        explicit_kill: false,
        agent_state: "exited".into(),
        ..Default::default()
    };

    // Respawn revives running/exit flags so wait_for_exit stays active for the new child.
    let _ = st.begin_respawn_child();
    assert!(st.running);
    assert!(!st.exit_emitted);
    assert_eq!(st.exit_code, None);
    assert_eq!(st.agent_state, "resuming");

    // Rollback on failure restores exact exited state.
    st.rollback_to_exited("/tmp".into(), Some("old-sid".into()), Some(137), false);
    assert!(!st.running);
    assert!(st.exit_emitted);
    assert_eq!(st.exit_code, Some(137));
    assert_eq!(st.agent_state, "exited");
    assert_eq!(st.acp_session_id.as_deref(), Some("old-sid"));

    // Successful commit after respawn flips back to live idle with new forked session id.
    let _ = st.begin_respawn_child();
    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "forked-sid".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({}),
        replayed_events: Vec::new(),
        was_fork: true,
        preserve_history: false,
        fork_parent: None,
        silent: false,
        new_epoch: "ep-revived".into(),
        synced_name: Some("Revived Session".into()),
    });
    assert!(st.running);
    assert!(!st.sleeping);
    assert!(!st.exit_emitted);
    assert_eq!(st.exit_code, None);
    assert_eq!(st.agent_state, "idle");
    assert_eq!(st.acp_session_id.as_deref(), Some("forked-sid"));
    assert_eq!(st.synced_session_name.as_deref(), Some("Revived Session"));
}

#[test]
fn commit_loaded_session_clears_stale_startup_model_target_and_unblocks_prompt_claim() {
    let mut st = SessionState {
        cwd: "/tmp".into(),
        acp_session_id: Some("old-sid".into()),
        running: true,
        sleeping: false,
        agent_state: "idle".into(),
        selected_model_id: Some("default".into()),
        startup_model_target: Some("deepseek-v4.1-flash".into()),
        pending_model_id: Some("deepseek-v4.1-flash".into()),
        ..Default::default()
    };
    st.child_settings.model = Some("default".into());

    let mut queue = VecDeque::new();
    queue.push_back(QueuedPrompt {
        queue_id: "q-1".into(),
        text: "check status".into(),
        attachments: Vec::new(),
        created_at_ms: 1,
        provider_id: None,
        provider_bound: true,
        client_req_id: None,
        merged_client_req_ids: Vec::new(),
        delivery_unknown: false,
        continuation: false,
        auto_retry_attempt: 0,
        goal_rev: Some(0),
    });
    st.queued_prompts = queue.clone();

    // Before commit_loaded_session, stale startup_model_target blocks prompt claim AND
    // idle_prompt_block_reason surfaces a concrete explanation instead of failing silently.
    assert!(st.plan_prompt_claim("claude", &queue, "t-1".into()).is_none());
    let reason = st.idle_prompt_block_reason("claude").expect("must explain model mismatch");
    assert!(reason.contains("deepseek-v4.1-flash"));

    // After commit_loaded_session, stale startup_model_target & pending_model_id are cleared
    // and the queued prompt can be claimed immediately.
    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "loaded-sid".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({ "models": { "currentModelId": "default" } }),
        replayed_events: Vec::new(),
        was_fork: false,
        preserve_history: false,
        fork_parent: None,
        silent: false,
        new_epoch: "ep-loaded".into(),
        synced_name: None,
    });
    assert!(st.startup_model_target.is_none());
    assert!(st.pending_model_id.is_none());
    assert!(st.plan_prompt_claim("claude", &queue, "t-2".into()).is_some());
}

#[test]
fn speed_config_restore_target_reapplies_enabled_codex_fast_mode_on_wake() {
    let prev = json!([
        { "id": "fast-mode", "category": "speed", "type": "select", "currentValue": "on" }
    ]);
    let resumed_off = json!([
        { "id": "fast-mode", "category": "speed", "type": "select", "currentValue": "off" }
    ]);
    let modern = json!([{"id":"fast-mode", "currentValue":"off",
        "options":[{"value":"off"},{"value":"fast"}]}]);
    assert_eq!(
        speed_config_restore_target(Some(&prev), Some(&modern)),
        Some(("fast-mode".into(), json!("fast")))
    );
    let ultra = json!([{"id":"fast-mode", "currentValue":"ultrafast"}]);
    assert_eq!(speed_config_restore_target(Some(&ultra), Some(&modern)), None);
    let resumed_bool_off = json!([
        { "id": "fast-mode", "category": "speed", "type": "boolean", "currentValue": false }
    ]);
    let resumed_already_on = json!([
        { "id": "fast-mode", "category": "speed", "type": "select", "currentValue": "on" }
    ]);
    assert_eq!(
        speed_config_restore_target(Some(&prev), Some(&resumed_off)),
        Some(("fast-mode".into(), json!("on")))
    );
    assert_eq!(
        speed_config_restore_target(Some(&prev), Some(&resumed_bool_off)),
        Some(("fast-mode".into(), json!(true)))
    );
    assert_eq!(
        speed_config_restore_target(Some(&prev), Some(&resumed_already_on)),
        None
    );
}

#[tokio::test]
async fn antigravity_and_claude_edit_last_message_requires_confirm_and_forks_at_previous_turn() {
    for (agent_id, expected_meta_key) in [("antigravity", "air-fork:msg-1"), ("claude", "claude-fork:uuid-1")] {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join(format!("fake_{agent_id}_fork_edit.py"));
        let log_path = dir.path().join(format!("fake_{agent_id}_fork_edit.log"));
        let body = r#"
import json, sys
log_path = sys.argv[1]
agent = sys.argv[2]
turn_n = 0
fork_n = 0
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method", "")
    params = msg.get("params", {})
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"sessionCapabilities": {"load": {}, "fork": {}}}
        }})
    elif method == "session/new":
        fork_n += 1
        sid = f"s-{agent}-{fork_n}"
        with open(log_path, "a") as fh:
            fh.write(f"new:{sid}\n")
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif method == "session/fork":
        fork_n += 1
        sid = f"s-{agent}-fork-{fork_n}"
        meta = params.get("_meta", {})
        air_mid = meta.get("jetbrains", {}).get("air", {}).get("fork", {}).get("messageId")
        cc_mid = meta.get("claudeCode", {}).get("options", {}).get("resumeSessionAt")
        with open(log_path, "a") as fh:
            if air_mid:
                fh.write(f"air-fork:{air_mid}\n")
            if cc_mid:
                fh.write(f"claude-fork:{cc_mid}\n")
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif method == "session/close":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        turn_n += 1
        sid = params.get("sessionId", "")
        text = "".join(b.get("text", "") for b in params.get("prompt", []) if b.get("type") == "text")
        with open(log_path, "a") as fh:
            fh.write(f"prompt:{sid}:{turn_n}:{text}\n")
        if agent == "antigravity":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "messageId": f"msg-{turn_n}", "content": {"type": "text", "text": f"reply:{text}"}}
            }})
        else:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "session_info_update", "_meta": {"omtAssistantUuid": f"uuid-{turn_n}"}}
            }})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"reply:{text}"}}
            }})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;
        std::fs::write(&script, body).unwrap();
        let mut desc = python_agent(agent_id, agent_id, &script);
        desc.args.push(log_path.to_string_lossy().into());
        desc.args.push(agent_id.into());
        let mgr = Arc::new(AcpManager::new(None));
        let cwd_str = dir.path().to_string_lossy().to_string();
        let (sess, tx, _rx) = spawn_test_acp_ready(&mgr, &format!("{agent_id}-fork-edit"), &cwd_str, desc).await;
        wait_test_acp_idle(&sess).await;

        // Turn 1
        sess.handle_viewer_command(
            ViewerCommand::Prompt {
                text: "First question".into(),
                attachments: Vec::new(),
                delivery: None,
                client_req_id: Some("r1".into()),
            },
            &tx,
        )
        .await;
        for _ in 0..80 {
            let done = {
                let st = sess.state.lock().unwrap();
                st.agent_state == "idle" && st.fork_edit_last_completed_msg_id.is_some()
            };
            if done { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(sess.state.lock().unwrap().edit_last_message_mode(), Some("fork"));
        assert_eq!(sess.state.lock().unwrap().fork_edit_prev_point, Some(ForkEditPoint::FreshSession));

        // Turn 2
        sess.handle_viewer_command(
            ViewerCommand::Prompt {
                text: "Second question with typo".into(),
                attachments: Vec::new(),
                delivery: None,
                client_req_id: Some("r2".into()),
            },
            &tx,
        )
        .await;
        for _ in 0..80 {
            let done = {
                let st = sess.state.lock().unwrap();
                st.agent_state == "idle" && st.fork_edit_user_turns == 2 && st.history.iter().any(|(ev, _)| {
                    ev.event["type"] == "agent_message_chunk"
                        && ev.event["text"].as_str().unwrap_or("").contains("reply:Second question with typo")
                })
            };
            if done { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(sess.state.lock().unwrap().edit_last_message_mode(), Some("fork"));

        // Unconfirmed fork edit MUST be rejected without calling session/fork.
        sess.handle_viewer_command(
            ViewerCommand::EditLastMessage {
                text: "Should not fork".into(),
                attachments: Vec::new(),
                client_req_id: Some("r2-unconfirmed".into()),
                confirm_fork: false,
            },
            &tx,
        )
        .await;
        assert!(
            sess.state.lock().unwrap().history.iter().any(|(ev, _)| {
                ev.event["type"] == "turn_error"
                    && ev.event["client_req_id"] == "r2-unconfirmed"
                    && ev.event["message"].as_str().unwrap_or("").contains("Confirm branching")
            }),
            "unconfirmed fork edit must emit turn_error"
        );
        let log_before = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(!log_before.contains(expected_meta_key), "must not fork before confirm: {log_before}");

        // Confirmed fork edit forks at Turn 1's messageId/UUID, emits turn_rewound with new sid, and sends corrected prompt.
        sess.handle_viewer_command(
            ViewerCommand::EditLastMessage {
                text: "Second question fixed".into(),
                attachments: Vec::new(),
                client_req_id: Some("r2-confirmed".into()),
                confirm_fork: true,
            },
            &tx,
        )
        .await;
        for _ in 0..80 {
            let done = sess.state.lock().unwrap().history.iter().any(|(ev, _)| {
                ev.event["type"] == "agent_message_chunk"
                    && ev.event["text"].as_str().unwrap_or("").contains("reply:Second question fixed")
            });
            if done { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let logged = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(logged.contains(expected_meta_key), "expected {expected_meta_key} in log: {logged}");
        assert!(logged.contains(&format!("prompt:s-{agent_id}-fork-2:3:Second question fixed")), "log: {logged}");
        let st = sess.state.lock().unwrap();
        assert_eq!(st.acp_session_id.as_deref(), Some(format!("s-{agent_id}-fork-2").as_str()));
        assert!(
            st.history.iter().any(|(ev, _)| {
                ev.event["type"] == "turn_rewound"
                    && ev.event["forked"] == true
                    && ev.event["acp_session_id"] == format!("s-{agent_id}-fork-2")
            }),
            "must emit turn_rewound with forked=true and new acp_session_id"
        );
        drop(st);
        sess.kill().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn acp_companion_sub_term_lifecycle_reuse_and_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("subterm_agent.py");
    std::fs::write(
        &script,
        r#"import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req: continue
    m = req.get("method", "")
    if m == "initialize":
        res = {"protocolVersion": 1, "agentCapabilities": {}}
    elif m == "session/new":
        res = {"sessionId": "subterm-acp-1"}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": res}) + "\n")
    sys.stdout.flush()
"#,
    )
    .unwrap();

    let cwd_str = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
    let mgr = Arc::new(AcpManager::new(None));
    let desc = python_agent("claude", "Claude Code", &script);
    let (sess, tx, mut rx) = spawn_test_acp_ready(&mgr, "acp-subterm-1", &cwd_str, desc).await;
    wait_test_acp_idle(&sess).await;

    // 1. Open companion PTY on the existing Agent session transport.
    sess.handle_viewer_command(
        ViewerCommand::SubTermOpen {
            cols: 90,
            rows: 26,
            cwd: None,
            restart: false,
            sender_id: "win-a".into(),
        },
        &tx,
    )
    .await;
    let ready_events = recv_through(&mut rx, "sub_term_ready").await;
    let ready = ready_events.last().unwrap();
    assert_eq!(ready["event"]["type"], "sub_term_ready");
    assert_eq!(ready["seq"], 0, "companion terminal events must stay ephemeral (seq=0)");
    assert_eq!(ready["event"]["reused"], false);
    assert_eq!(ready["event"]["cols"], 90);
    assert_eq!(ready["event"]["rows"], 26);

    // 2. Send input and verify output arrives over the same Agent channel.
    sess.handle_viewer_command(
        ViewerCommand::SubTermInput {
            data: "echo OMT_SUBTERM_MARKER_42\n".into(),
            data_b64: String::new(),
        },
        &tx,
    )
    .await;
    let mut collected = String::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !collected.contains("OMT_SUBTERM_MARKER_42") {
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            let v = decode_event(&msg);
            if v["event"]["type"] == "sub_term_output"
                && let Some(b64) = v["event"]["data_b64"].as_str()
                && let Ok(bytes) = BASE64.decode(b64.as_bytes())
            {
                collected.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    assert!(
        collected.contains("OMT_SUBTERM_MARKER_42"),
        "expected marker in companion terminal output, got: {collected:?}"
    );

    // 3. Reopening without restart reuses the running PTY, replays a VT100 snapshot,
    //    and broadcasts sub_term_resized when dimensions change.
    sess.handle_viewer_command(
        ViewerCommand::SubTermOpen {
            cols: 100,
            rows: 30,
            cwd: None,
            restart: false,
            sender_id: "win-b".into(),
        },
        &tx,
    )
    .await;
    let reused_events = recv_through(&mut rx, "sub_term_ready").await;
    let reused = reused_events.last().unwrap();
    assert_eq!(reused["event"]["reused"], true);
    assert_eq!(reused["event"]["snapshot"], true);
    assert_eq!(reused["event"]["cols"], 100);
    assert_eq!(reused["event"]["rows"], 30);
    let replay_b64 = reused["event"]["replay_b64"].as_str().unwrap_or("");
    let replay_text = String::from_utf8_lossy(&BASE64.decode(replay_b64.as_bytes()).unwrap_or_default()).into_owned();
    assert!(
        replay_text.contains("OMT_SUBTERM_MARKER_42"),
        "reused companion terminal must replay VT100 snapshot: {replay_text:?}"
    );
    let open_resized = recv_through(&mut rx, "sub_term_resized").await;
    assert_eq!(open_resized.last().unwrap()["event"]["cols"], 100);
    assert_eq!(open_resized.last().unwrap()["event"]["rows"], 30);
    assert_eq!(open_resized.last().unwrap()["event"]["sender_id"], "win-b");

    // 3b. Resizing from win-b broadcasts sub_term_resized to all subscribers.
    sess.handle_viewer_command(
        ViewerCommand::SubTermResize {
            cols: 72,
            rows: 20,
            sender_id: "win-b".into(),
        },
        &tx,
    )
    .await;
    let resized_events = recv_through(&mut rx, "sub_term_resized").await;
    let resized = resized_events.last().unwrap();
    assert_eq!(resized["event"]["cols"], 72);
    assert_eq!(resized["event"]["rows"], 20);
    assert_eq!(resized["event"]["sender_id"], "win-b");

    // 4. Child-process check: launching a background sleep makes non-forced close
    //    return sub_term_close_confirm instead of killing the shell.
    sess.handle_viewer_command(
        ViewerCommand::SubTermInput {
            data: "sleep 30 &\n".into(),
            data_b64: String::new(),
        },
        &tx,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    sess.handle_viewer_command(ViewerCommand::SubTermClose { force: false }, &tx)
        .await;
    let confirm_events = recv_through(&mut rx, "sub_term_close_confirm").await;
    let confirm = confirm_events.last().unwrap();
    let children: Vec<&str> = confirm["event"]["children"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    assert!(
        !children.is_empty(),
        "expected running child process in close confirm, got: {children:?}"
    );
    assert!(
        sess.sub_term.lock().unwrap().is_some(),
        "non-forced close with running child must keep companion PTY alive"
    );

    // 5. Forced close terminates the companion PTY and broadcasts sub_term_closed.
    sess.handle_viewer_command(ViewerCommand::SubTermClose { force: true }, &tx)
        .await;
    let closed_events = recv_through(&mut rx, "sub_term_closed").await;
    assert_eq!(closed_events.last().unwrap()["event"]["type"], "sub_term_closed");
    assert!(sess.sub_term.lock().unwrap().is_none());

    // 5. Companion terminal output must NEVER pollute the Agent conversation history.
    assert!(
        !sess.state.lock().unwrap().history.iter().any(|(ev, _)| {
            ev.event["type"].as_str().is_some_and(|t| t.starts_with("sub_term_"))
        }),
        "sub_term events must never be stored in ACP transcript history"
    );

    sess.kill().await;
}
