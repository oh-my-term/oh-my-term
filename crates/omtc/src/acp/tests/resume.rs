use super::*;

#[test]
fn parse_session_capabilities_and_list_result_handles_variants() {
    let caps = json!({
        "loadSession": true,
        "sessionCapabilities": {
            "list": {},
            "fork": {}
        }
    });
    assert_eq!(parse_session_capabilities(Some(&caps)), (true, true, true));

    let caps_minimal = json!({ "loadSession": true });
    assert_eq!(
        parse_session_capabilities(Some(&caps_minimal)),
        (true, false, false)
    );
    assert_eq!(parse_session_capabilities(None), (false, false, false));

    let reply = json!({
        "sessions": [
            {
                "sessionId": "hist-1",
                "cwd": "/tmp/a",
                "title": "Fix bug",
                "updatedAt": "2026-12-12T08:00:00Z"
            },
            {
                "session_id": "hist-2",
                "cwd": "/tmp/b"
            }
        ],
        "nextCursor": "cur-2"
    });
    let page = parse_acp_session_list_result("claude", &reply, true, true, true);
    assert_eq!(page.agent_id, "claude");
    assert_eq!(page.sessions.len(), 2);
    assert_eq!(page.sessions[0].session_id, "hist-1");
    assert_eq!(page.sessions[0].title, "Fix bug");
    assert_eq!(page.sessions[1].session_id, "hist-2");
    assert_eq!(page.next_cursor.as_deref(), Some("cur-2"));
    assert!(page.supports_list && page.supports_load && page.supports_fork);
}

#[test]
fn parse_goal_command_and_air_goal_update_handles_variants() {
    assert_eq!(parse_goal_command("/goal"), None);
    assert_eq!(parse_goal_command("/goals list"), None);
    assert_eq!(
        parse_goal_command("/goal Ship v5.6.2\nwith tests"),
        Some(GoalCommand::Set("Ship v5.6.2\nwith tests".into()))
    );
    assert_eq!(parse_goal_command("/goal clear"), Some(GoalCommand::Clear));
    assert_eq!(parse_goal_command("/goal cancel"), Some(GoalCommand::Clear));
    assert_eq!(parse_goal_command("/goal pause"), Some(GoalCommand::Pause));
    assert_eq!(parse_goal_command("/goal resume"), Some(GoalCommand::Resume));

    let meta_set = json!({
        "sessionUpdate": "session_info_update",
        "_meta": {
            "jetbrains": {
                "air": {
                    "version": 1,
                    "goal": {
                        "objective": "Verify Codex goal",
                        "status": "active",
                        "updatedAt": 1700000000000u64
                    }
                }
            }
        }
    });
    let parsed = parse_air_goal_update(&meta_set).unwrap().unwrap();
    assert_eq!(parsed.objective, "Verify Codex goal");
    assert_eq!(parsed.status, "active");

    let meta_clear = json!({
        "sessionUpdate": "session_info_update",
        "_meta": { "jetbrains": { "air": { "goal": null } } }
    });
    assert_eq!(parse_air_goal_update(&meta_clear), Some(None));
    assert!(native_permission_within("codex", AcpPermissionMode::Yolo, "agent"));
    assert!(!native_permission_within("codex", AcpPermissionMode::Ask, "agent"));
    assert!(!native_permission_within("codex", AcpPermissionMode::AutoEdit, "agent"));
}

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_resume_list_load_set_cwd_and_goal_lifecycle() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let dir_a_str = dir_a.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let dir_b_str = dir_b.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let script = dir_a.path().join("acp_resume_goal_agent.py");
        let py = format!(
            r#"import json, os, sys
cwd_a = {dir_a_json}
cwd_b = {dir_b_json}
reject_cross_cwd = os.environ.get("ACP_TEST_REJECT_CROSS_CWD") == "1"
session_counter = 0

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
    params = msg.get("params") or {{}}
    if method == "initialize":
        send({{
            "jsonrpc": "2.0", "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "ResumeGoalAgent", "version": "1.0.0"}},
                "agentCapabilities": {{
                    "loadSession": True,
                    "sessionCapabilities": {{"list": {{}}, "fork": {{}}}}
                }}
            }}
        }})
    elif method == "session/list":
        send({{
            "jsonrpc": "2.0", "id": mid,
            "result": {{
                "sessions": [
                    {{"sessionId": "hist-a", "cwd": cwd_a, "title": "History A", "updatedAt": "2026-12-12T08:00:00Z"}},
                    {{"sessionId": "hist-b", "cwd": cwd_b, "title": "History B", "updatedAt": "2026-12-12T09:00:00Z"}}
                ],
                "nextCursor": "next-1"
            }}
        }})
    elif method == "session/new":
        session_counter += 1
        send({{
            "jsonrpc": "2.0", "id": mid,
            "result": {{"sessionId": f"fresh-{{session_counter}}"}}
        }})
    elif method == "session/load":
        sid = params.get("sessionId", "")
        req_cwd = params.get("cwd", "")
        if sid == "bad-session":
            send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32000, "message": "session not found"}}}})
            continue
        if reject_cross_cwd and sid == "hist-a" and req_cwd != cwd_a:
            send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32603, "message": "cross cwd unsupported"}}}})
            continue
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "user_message_chunk", "content": {{"type": "text", "text": "Hello "}}}}}}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "user_message_chunk", "content": {{"type": "text", "text": f"from {{sid}}"}}}}}}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "tool_call", "toolCallId": f"tc-{{sid}}", "title": "Read file", "kind": "read", "status": "completed"}}}}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": f"Replayed {{sid}} in {{req_cwd}}"}}}}}}}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": sid}}}})
    elif method == "session/fork":
        sid = params.get("sessionId", "")
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": f"forked-{{sid}}"}}}})
    elif method == "_session/goal":
        sid = params.get("sessionId", "")
        action = params.get("action", "")
        obj = params.get("objective", "")
        goal_meta = None if action == "clear" else {{"objective": obj, "status": "active"}}
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "session_info_update", "_meta": {{"jetbrains": {{"air": {{"version": 1, "goal": goal_meta}}}}}}}}}}}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
    elif method == "session/prompt":
        sid = params.get("sessionId", "")
        prompt_blocks = params.get("prompt") or []
        first_text = prompt_blocks[0].get("text", "") if prompt_blocks else ""
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": sid, "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": f"echo:{{first_text}}"}}}}}}}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
"#,
            dir_a_json = serde_json::to_string(&dir_a_str).unwrap(),
            dir_b_json = serde_json::to_string(&dir_b_str).unwrap(),
        );
        std::fs::write(&script, py).unwrap();

        let store_dir = dir_a.path().join("store");
        let mgr = Arc::new(AcpManager::new_with_store_dir(store_dir));
        let desc = python_agent("opencode", "ResumeGoalAgent", &script);

        let (tx, mut rx) = mpsc::channel(256);
        let (session, _) = mgr
            .create_session_with_descriptor_checked(
                "acp-resume-1".into(),
                "Resume Test".into(),
                dir_a_str.clone(),
                desc.clone(),
                String::new(),
                AcpPermissionMode::Ask,
                None,
                Some(("hist-a".into(), false)),
                HashMap::new(),
                Some((tx.clone(), 0)),
                0,
                0,
            )
            .await
            .unwrap();
        *session.test_descriptor.lock().unwrap() = Some(desc.clone());

        let mut saw_ready = false;
        let mut saw_user_replay = false;
        let mut saw_assistant_replay = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_ready {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                let v = decode_event(&msg);
                match v["event"]["type"].as_str() {
                    Some("user_message") => {
                        if v["event"]["text"] == "Hello from hist-a" {
                            saw_user_replay = true;
                        }
                    }
                    Some("agent_message_chunk") => {
                        if v["event"]["text"]
                            .as_str()
                            .unwrap_or("")
                            .contains("Replayed hist-a")
                        {
                            saw_assistant_replay = true;
                        }
                    }
                    Some("session_ready") => {
                        assert_eq!(v["event"]["acp_session_id"], "hist-a");
                        assert_eq!(v["event"]["capabilities"]["list_sessions"], true);
                        saw_ready = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_ready, "expected session_ready after initial resume");
        assert!(saw_user_replay, "expected coalesced user_message from replay");
        assert!(saw_assistant_replay, "expected assistant replay chunk");

        // 1. In-session list_sessions
        session
            .handle_viewer_command(
                ViewerCommand::ListSessions {
                    cwd: None,
                    cursor: None,
                },
                &tx,
            )
            .await;
        let mut saw_list = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_list {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                let v = decode_event(&msg);
                if v["event"]["type"] == "session_list_result" {
                    assert_eq!(v["event"]["sessions"].as_array().unwrap().len(), 2);
                    assert_eq!(v["event"]["next_cursor"], "next-1");
                    saw_list = true;
                }
            }
        }
        assert!(saw_list, "expected session_list_result");

        // 2. /goal command sets active_goal and forwards `/goal ...` prompt to opencode
        session
            .handle_viewer_command(
                ViewerCommand::Prompt {
                    text: "/goal Finish integration".into(),
                    attachments: Vec::new(),
                    delivery: None,
                    client_req_id: Some("req-goal-1".into()),
                },
                &tx,
            )
            .await;
        let mut saw_goal_echo = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_goal_echo {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                let v = decode_event(&msg);
                if v["event"]["type"] == "agent_message_chunk"
                    && v["event"]["text"] == "echo:/goal Finish integration"
                {
                    saw_goal_echo = true;
                }
            }
        }
        assert!(saw_goal_echo, "expected /goal prompt forwarded to opencode");
        {
            let st = session.state.lock().unwrap();
            assert_eq!(
                st.active_goal.as_ref().map(|g| g.objective.as_str()),
                Some("Finish integration")
            );
        }

        // Wait briefly for turn_done to clear turn_active
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if !session.state.lock().unwrap().turn_active {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 3. Failed load_session preserves previous transcript & acp_session_id
        let prev_epoch = session.state.lock().unwrap().history_epoch.clone();
        assert!(session.try_preclaim_provider_switch());
        session
            .load_external_session("bad-session".into(), None, false, None)
            .await;
        {
            let st = session.state.lock().unwrap();
            assert_eq!(st.acp_session_id.as_deref(), Some("hist-a"));
            assert_eq!(st.history_epoch, prev_epoch);
        }

        // 4. Cross-cwd load_session replaces history, advances epoch, and notifies resync
        assert!(session.try_preclaim_provider_switch());
        session
            .load_external_session("hist-b".into(), Some(dir_b_str.clone()), false, None)
            .await;
        {
            let st = session.state.lock().unwrap();
            assert_eq!(st.acp_session_id.as_deref(), Some("hist-b"));
            assert_eq!(st.current_cwd(), dir_b_str);
            assert_ne!(st.history_epoch, prev_epoch);
            let has_b_user = st.history.iter().any(|(e, _)| {
                e.event["type"] == "user_message" && e.event["text"] == "Hello from hist-b"
            });
            assert!(has_b_user, "expected hist-b user replay in history");
        }

        // 5. set_cwd back to dir_a preserves context
        assert!(session.try_preclaim_provider_switch());
        session.change_cwd(dir_a_str.clone()).await;
        {
            let st = session.state.lock().unwrap();
            assert_eq!(st.current_cwd(), dir_a_str);
            assert_eq!(st.acp_session_id.as_deref(), Some("hist-b"));
        }

        // 6. set_cwd when agent rejects cross-cwd session/load falls back to session/new
        let mut desc_reject = desc.clone();
        desc_reject
            .env
            .insert("ACP_TEST_REJECT_CROSS_CWD".into(), "1".into());
        *session.test_descriptor.lock().unwrap() = Some(desc_reject);
        {
            let mut st = session.state.lock().unwrap();
            st.acp_session_id = Some("hist-a".into());
        }
        assert!(session.try_preclaim_provider_switch());
        session.change_cwd(dir_b_str.clone()).await;
        {
            let st = session.state.lock().unwrap();
            assert_eq!(st.current_cwd(), dir_b_str);
            assert_eq!(st.acp_session_id.as_deref(), Some("fresh-1"));
        }

        session.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_codex_goal_uses_extension_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_str = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let script = dir.path().join("codex_goal_agent.py");
        let py = r#"import json, sys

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
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentInfo": {"name": "CodexTest", "version": "1.0.0"}, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "codex-s1"}})
    elif method == "_session/goal":
        sid = params.get("sessionId", "")
        action = params.get("action", "")
        obj = params.get("objective", "")
        goal_meta = None if action == "clear" else {"objective": obj, "status": "paused" if action == "pause" else "active"}
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "session_info_update", "_meta": {"jetbrains": {"air": {"version": 1, "goal": goal_meta}}}}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"ok": True}})
"#;
        std::fs::write(&script, py).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        let desc = python_agent("codex", "CodexTest", &script);
        let (tx, mut rx) = mpsc::channel(128);
        let (session, _) = mgr
            .create_session_with_descriptor_checked(
                "acp-codex-goal-1".into(),
                "Codex Goal".into(),
                cwd_str,
                desc,
                String::new(),
                AcpPermissionMode::Yolo,
                None,
                None,
                HashMap::new(),
                Some((tx.clone(), 0)),
                0,
                0,
            )
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                let v = decode_event(&msg);
                if v["event"]["type"] == "session_ready" {
                    break;
                }
            }
        }
        session
            .handle_viewer_command(
                ViewerCommand::SetGoal {
                    goal: "Ship release cleanly".into(),
                    action: None,
                },
                &tx,
            )
            .await;
        {
            let st = session.state.lock().unwrap();
            let g = st.active_goal.as_ref().expect("active_goal set via _session/goal");
            assert_eq!(g.objective, "Ship release cleanly");
            assert_eq!(g.status, "active");
        }
        session
            .handle_viewer_command(
                ViewerCommand::SetGoal {
                    goal: String::new(),
                    action: Some("clear".into()),
                },
                &tx,
            )
            .await;
        assert!(session.state.lock().unwrap().active_goal.is_none());
        session.kill().await;
    }

    #[tokio::test]
    async fn codex_goal_set_confirms_on_session_info_update_when_rpc_waits_for_turn() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_str = dir.path().to_str().unwrap().to_string();
        let script = dir.path().join("mock_codex_long_goal.py");
        let py = r#"import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

pending_set_id = None

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentInfo": {"name": "CodexTest", "version": "1.0.0"}, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "codex-long-1"}})
    elif method == "_session/goal":
        sid = params.get("sessionId", "")
        action = params.get("action", "")
        obj = params.get("objective", "")
        if action == "set":
            # Simulate codex-acp's runGoalSet: immediately push session_info_update
            # for the active goal, but hold the `_session/goal` RPC response open
            # until the active turn finishes (simulated here when `clear` arrives).
            pending_set_id = mid
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "session_info_update", "_meta": {"jetbrains": {"air": {"version": 1, "goal": {"objective": obj, "status": "active"}}}}}}})
        elif action == "clear":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "session_info_update", "_meta": {"jetbrains": {"air": {"version": 1, "goal": None}}}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {}})
            # Now release the stale earlier `set` RPC response; it must NOT resurrect the cleared goal.
            if pending_set_id is not None:
                send({"jsonrpc": "2.0", "id": pending_set_id, "result": {}})
                pending_set_id = None
"#;
        std::fs::write(&script, py).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        let desc = python_agent("codex", "CodexTest", &script);
        let (tx, mut rx) = mpsc::channel(128);
        let (session, _) = mgr
            .create_session_with_descriptor_checked(
                "acp-codex-goal-long-1".into(),
                "Codex Long Goal".into(),
                cwd_str,
                desc,
                String::new(),
                AcpPermissionMode::Yolo,
                None,
                None,
                HashMap::new(),
                Some((tx.clone(), 0)),
                0,
                0,
            )
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                let v = decode_event(&msg);
                if v["event"]["type"] == "session_ready" {
                    break;
                }
            }
        }

        // Must complete promptly via session_info_update even though `_session/goal` RPC never replied yet.
        tokio::time::timeout(
            Duration::from_secs(3),
            session.handle_viewer_command(
                ViewerCommand::SetGoal {
                    goal: "Build custom engine".into(),
                    action: None,
                },
                &tx,
            ),
        )
        .await
        .expect("SetGoal should confirm promptly via session_info_update without waiting for turn completion");

        {
            let st = session.state.lock().unwrap();
            let g = st.active_goal.as_ref().expect("active_goal confirmed via session_info_update");
            assert_eq!(g.objective, "Build custom engine");
            assert_eq!(g.status, "active");
        }

        // Clearing releases the stale earlier `set` RPC; verify active_goal stays None and no turn_error was emitted.
        tokio::time::timeout(
            Duration::from_secs(3),
            session.handle_viewer_command(
                ViewerCommand::SetGoal {
                    goal: String::new(),
                    action: Some("clear".into()),
                },
                &tx,
            ),
        )
        .await
        .expect("Clear should succeed promptly");

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            session.state.lock().unwrap().active_goal.is_none(),
            "late resolution of earlier _session/goal must not resurrect cleared goal"
        );
        while let Ok(msg) = rx.try_recv() {
            let v = decode_event(&msg);
            assert_ne!(
                v["event"]["type"], "turn_error",
                "must not emit false turn_error for long-running Codex _session/goal: {v}"
            );
        }
        session.kill().await;
    }

#[test]
fn detect_goal_completion_marker_ignores_code_and_reads_protocol_comments() {
    assert_eq!(
        detect_goal_completion_marker("All done.\n\n<!-- GOAL_COMPLETE -->"),
        Some("complete")
    );
    assert_eq!(
        detect_goal_completion_marker("Stopped by user.\n<!-- GOAL_CANCELLED -->"),
        Some("cancelled")
    );
    assert_eq!(
        detect_goal_completion_marker("Mentioned `<!-- GOAL_COMPLETE -->` inline."),
        None
    );
    assert_eq!(
        detect_goal_completion_marker("```html\n<!-- GOAL_COMPLETE -->\n```"),
        None
    );
    assert_eq!(
        detect_goal_completion_marker("~~~html\n<!-- GOAL_COMPLETE -->\n~~~"),
        None
    );
    assert_eq!(
        detect_goal_completion_marker("Inline ``<!-- GOAL_COMPLETE -->`` ok."),
        None
    );
    assert_eq!(
        detect_goal_completion_marker("<!--GOAL_COMPLETE-->"),
        Some("complete")
    );
    // Same line with multiple markers takes the last one (parity with omta).
    assert_eq!(
        detect_goal_completion_marker("<!-- GOAL_COMPLETE --> then <!-- GOAL_CANCELLED -->"),
        Some("cancelled")
    );
}

#[test]
fn sanitize_historical_session_title_strips_utf8_truncation_artifacts() {
    assert_eq!(
        sanitize_historical_session_title(
            "仅阅读当前输入里的源码摘录，禁止使用任何工具，包括命\u{FFFD}\u{FFFD}...",
            200
        ),
        "仅阅读当前输入里的源码摘录，禁止使用任何工具，包括命..."
    );
    assert_eq!(
        sanitize_historical_session_title(
            "你是独立评审员。请完全根据下面给出的、带行号的当前财\u{FFFD}...",
            200
        ),
        "你是独立评审员。请完全根据下面给出的、带行号的当前财..."
    );
    assert_eq!(
        sanitize_historical_session_title("中文标题结尾乱码\u{FFFD}\u{FFFD}", 200),
        "中文标题结尾乱码…"
    );
    let long_zh = "中文".repeat(60);
    let truncated = sanitize_historical_session_title(&long_zh, 20);
    assert!(!truncated.contains('\u{FFFD}'));
    assert!(truncated.ends_with('…'));
    assert!(truncated.len() <= 20 + '…'.len_utf8());
}

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_rename_session_adapts_rpc_slash_and_pi_without_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_str = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let log_codex = dir.path().join("codex.log");
        let log_claude = dir.path().join("claude.log");
        let log_pi_no_cmd = dir.path().join("pi_nocmd.log");
        let log_pi_with_name = dir.path().join("pi_name.log");
        let script = dir.path().join("rename_agent.py");
        let py = r#"import json, os, sys

log_path = os.environ["ACP_RENAME_LOG"]
mode = os.environ["ACP_RENAME_MODE"]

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
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentInfo": {"name": "RenameTest", "version": "1.0.0"}, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s-1"}})
        if mode == "pi_with_name":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-1", "update": {"sessionUpdate": "available_commands_update", "availableCommands": [{"name": "name", "description": "Set session name"}]}}})
    elif method == "session/set_title":
        log({"method": method, "params": params})
        if mode == "codex_rpc":
            send({"jsonrpc": "2.0", "id": mid, "result": {"title": params.get("title")}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
    elif method == "session/prompt":
        text = "".join(b.get("text", "") for b in (params.get("prompt") or []) if isinstance(b, dict))
        log({"method": method, "text": text})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;
        std::fs::write(&script, py).unwrap();
        let mgr = Arc::new(AcpManager::new(None));

        async fn spawn_and_ready(
            mgr: &Arc<AcpManager>,
            id: &str,
            cwd: &str,
            desc: AcpAgentDescriptor,
        ) -> (Arc<AcpSession>, mpsc::Sender<TerminalMessage>, mpsc::Receiver<TerminalMessage>) {
            let (tx, mut rx) = mpsc::channel(128);
            let (sess, _) = mgr
                .create_session_with_descriptor_checked(
                    id.into(),
                    "old".into(),
                    cwd.into(),
                    desc,
                    String::new(),
                    AcpPermissionMode::Ask,
                    None,
                    None,
                    HashMap::new(),
                    Some((tx.clone(), 0)),
                    0,
                    0,
                )
                .await
                .unwrap();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                    let v = decode_event(&msg);
                    if v["event"]["type"] == "session_ready" {
                        break;
                    }
                }
            }
            (sess, tx, rx)
        }

        async fn wait_idle(sess: &AcpSession) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                let st = sess.state.lock().unwrap();
                if st.agent_state == "idle" && !st.turn_active {
                    return;
                }
                drop(st);
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }

        // 1. Codex uses session/set_title RPC without sending a prompt turn.
        let mut desc_codex = python_agent("codex", "Codex", &script);
        desc_codex.env.insert("ACP_RENAME_LOG".into(), log_codex.to_string_lossy().into_owned());
        desc_codex.env.insert("ACP_RENAME_MODE".into(), "codex_rpc".into());
        let (s_codex, tx_codex, _rx_codex) = spawn_and_ready(&mgr, "rename-codex", &cwd_str, desc_codex).await;
        wait_idle(&s_codex).await;
        s_codex
            .handle_viewer_command(
                ViewerCommand::RenameSession {
                    name: "New Codex Title".into(),
                },
                &tx_codex,
            )
            .await;
        let codex_log = std::fs::read_to_string(&log_codex).unwrap();
        assert!(codex_log.contains("session/set_title"), "codex log: {codex_log}");
        assert!(codex_log.contains("New Codex Title"), "codex log: {codex_log}");
        assert!(!codex_log.contains("session/prompt"), "codex must not send prompt when RPC succeeds");
        {
            let st = s_codex.state.lock().unwrap();
            assert!(
                st.history.iter().any(|(ev, _)| {
                    ev.event["type"] == "system_notice"
                        && ev.event["kind"] == "session_renamed"
                        && ev.event["name"] == "New Codex Title"
                }),
                "native RPC rename should record a session_renamed system_notice in history"
            );
        }
        s_codex.kill().await;

        // 2. Claude does NOT send bogus `/rename` prompt turns when RPC returns -32601;
        // instead it preserves OMT's own session name (pinned) and persists native
        // custom-title on disk when the Claude session JSONL exists.
        let mut desc_claude = python_agent("claude", "Claude", &script);
        desc_claude.env.insert("ACP_RENAME_LOG".into(), log_claude.to_string_lossy().into_owned());
        desc_claude.env.insert("ACP_RENAME_MODE".into(), "slash_only".into());
        let (s_claude, tx_claude, _rx_claude) = spawn_and_ready(&mgr, "rename-claude", &cwd_str, desc_claude).await;
        wait_idle(&s_claude).await;
        s_claude
            .handle_viewer_command(
                ViewerCommand::RenameSession {
                    name: "Claude Task".into(),
                },
                &tx_claude,
            )
            .await;
        wait_idle(&s_claude).await;
        let claude_log = std::fs::read_to_string(&log_claude).unwrap();
        assert!(claude_log.contains("session/set_title"), "claude log: {claude_log}");
        assert!(
            !claude_log.contains("session/prompt"),
            "claude without advertised /rename must not send prompt turn: {claude_log}"
        );
        {
            let st = s_claude.state.lock().unwrap();
            assert_eq!(st.synced_session_name.as_deref(), Some("Claude Task"));
            assert!(st.omt_name_pinned);
        }
        // Verify disk custom-title persistence & session/list title overlay helper directly.
        let fake_projects = dir.path().join("claude-projects");
        let fake_proj = fake_projects.join("-tmp-demo");
        std::fs::create_dir_all(fake_proj.join("s-1")).unwrap();
        std::fs::write(
            fake_proj.join("s-1.jsonl"),
            r#"{"type":"user","message":{"role":"user","content":"Unknown skill: rename"}}"#,
        )
        .unwrap();
        assert!(persist_claude_custom_title_in(&fake_projects, "s-1", "Claude Task"));
        let mut page = AcpSessionListPage {
            agent_id: "claude".into(),
            sessions: vec![AcpHistoricalSessionInfo {
                session_id: "s-1".into(),
                cwd: "/tmp/demo".into(),
                title: "Unknown skill: rename".into(),
                updated_at: String::new(),
            }],
            next_cursor: None,
            supports_list: true,
            supports_load: true,
            supports_fork: true,
        };
        overlay_claude_custom_titles_in(&fake_projects, &mut page);
        assert_eq!(page.sessions[0].title, "Claude Task");
        assert!(
            std::fs::read_to_string(fake_proj.join("s-1").join("custom-title.json"))
                .unwrap()
                .contains("Claude Task")
        );
        s_claude.kill().await;

        // 3. Pi without advertised rename/name command skips slash prompt and preserves OMT name.
        let mut desc_pi_no = python_agent("pi", "Pi", &script);
        desc_pi_no.env.insert("ACP_RENAME_LOG".into(), log_pi_no_cmd.to_string_lossy().into_owned());
        desc_pi_no.env.insert("ACP_RENAME_MODE".into(), "pi_no_cmd".into());
        let (s_pi_no, tx_pi_no, _rx_pi_no) = spawn_and_ready(&mgr, "rename-pi-no", &cwd_str, desc_pi_no).await;
        wait_idle(&s_pi_no).await;
        s_pi_no
            .handle_viewer_command(
                ViewerCommand::RenameSession {
                    name: "Pi Silent".into(),
                },
                &tx_pi_no,
            )
            .await;
        let pi_no_log = std::fs::read_to_string(&log_pi_no_cmd).unwrap();
        assert!(pi_no_log.contains("session/set_title"));
        assert!(!pi_no_log.contains("session/prompt"), "pi without plugin must not send LLM prompt: {pi_no_log}");
        {
            let st = s_pi_no.state.lock().unwrap();
            assert_eq!(st.synced_session_name.as_deref(), Some("Pi Silent"));
            assert!(st.omt_name_pinned);
        }
        s_pi_no.kill().await;

        // 4. Pi with advertised /name command falls back to /name <title>.
        let mut desc_pi_name = python_agent("pi", "Pi", &script);
        desc_pi_name.env.insert("ACP_RENAME_LOG".into(), log_pi_with_name.to_string_lossy().into_owned());
        desc_pi_name.env.insert("ACP_RENAME_MODE".into(), "pi_with_name".into());
        let (s_pi_name, tx_pi_name, _rx_pi_name) = spawn_and_ready(&mgr, "rename-pi-name", &cwd_str, desc_pi_name).await;
        wait_idle(&s_pi_name).await;
        // Wait briefly for available_commands_update notification to arrive.
        for _ in 0..20 {
            if s_pi_name.state.lock().unwrap().has_command("name") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        s_pi_name
            .handle_viewer_command(
                ViewerCommand::RenameSession {
                    name: "Pi Named".into(),
                },
                &tx_pi_name,
            )
            .await;
        wait_idle(&s_pi_name).await;
        let pi_name_log = std::fs::read_to_string(&log_pi_with_name).unwrap();
        assert!(pi_name_log.contains("/name Pi Named"), "pi name log: {pi_name_log}");
        s_pi_name.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_fork_replays_history_and_closes_previous_session() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_str = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let log_path = dir.path().join("fork_agent.log");
        let script = dir.path().join("fork_agent.py");
        let py = r#"import json, os, sys

log_path = os.environ["ACP_FORK_LOG"]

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
    log({"method": method, "params": params})
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Codex", "version": "1.0.0"},
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"list": {}, "fork": {}}
                },
            },
        })
    elif method == "session/fork":
        # Match real codex-acp / claude-code-acp: session/fork returns new sessionId without replaying history.
        src = params.get("sessionId", "")
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": f"forked-{src}"}})
    elif method == "session/load":
        sid = params.get("sessionId", "")
        if sid != "forked-read-only-parent":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": f"Prompt for {sid}"}}}})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"Reply for {sid}"}}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "_session/read":
        sid = params.get("sessionId", "")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": f"ReadOnly prompt {sid}"}}}})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"ReadOnly reply {sid}"}}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/close":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#;
        std::fs::write(&script, py).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        let mut desc = python_agent("codex", "Codex", &script);
        desc.env
            .insert("ACP_FORK_LOG".into(), log_path.to_string_lossy().into_owned());

        // 1A: Create new session with fork=true -> must follow up with session/load and replay history.
        let (tx, mut rx) = mpsc::channel(256);
        let (sess, _) = mgr
            .create_session_with_descriptor_checked(
                "fork-create-1".into(),
                "Forked".into(),
                cwd_str.clone(),
                desc,
                String::new(),
                AcpPermissionMode::Ask,
                None,
                Some(("parent-1".into(), true)),
                HashMap::new(),
                Some((tx.clone(), 0)),
                0,
                0,
            )
            .await
            .unwrap();

        let mut seen_events = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                let v = decode_event(&msg);
                let ev = v["event"].clone();
                let is_ready = ev["type"] == "session_ready";
                seen_events.push(ev);
                if is_ready {
                    break;
                }
            }
        }
        assert!(
            seen_events.iter().any(|e| e["type"] == "user_message"
                && e["text"] == "Prompt for forked-parent-1"),
            "new-session fork must replay user history, got: {seen_events:?}"
        );
        assert!(
            seen_events.iter().any(|e| e["type"] == "agent_message_chunk"
                && e["text"] == "Reply for forked-parent-1"),
            "new-session fork must replay assistant history, got: {seen_events:?}"
        );

        // 1B: In-session fork -> must replay history AND call session/close on old forked-parent-1.
        sess.load_external_session("parent-2".into(), None, true, None).await;
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.acp_session_id.as_deref(), Some("forked-parent-2"));
            let texts: Vec<String> = st
                .history
                .iter()
                .filter_map(|(w, _)| w.event.get("text").and_then(Value::as_str).map(String::from))
                .collect();
            assert!(
                texts.iter().any(|t| t.contains("Prompt for forked-parent-2")),
                "in-session fork must retain replayed user message, got: {texts:?}"
            );
            assert!(
                texts.iter().any(|t| t.contains("Reply for forked-parent-2")),
                "in-session fork must retain replayed assistant message, got: {texts:?}"
            );
        }

        // 1C: When post-fork session/load replays 0 items, Codex falls back to _session/read(source).
        sess.load_external_session("read-only-parent".into(), None, true, None)
            .await;
        {
            let st = sess.state.lock().unwrap();
            assert_eq!(st.acp_session_id.as_deref(), Some("forked-read-only-parent"));
            let texts: Vec<String> = st
                .history
                .iter()
                .filter_map(|(w, _)| w.event.get("text").and_then(Value::as_str).map(String::from))
                .collect();
            assert!(
                texts.iter().any(|t| t.contains("ReadOnly prompt read-only-parent")),
                "codex _session/read fallback must replay history, got: {texts:?}"
            );
        }

        let rpc_log = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            rpc_log.contains("\"method\": \"session/close\"")
                && rpc_log.contains("\"sessionId\": \"forked-parent-1\""),
            "switching sessions must send session/close for previous session: {rpc_log}"
        );
        sess.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_resume_sleeps_idle_sibling_and_retries_released_codex_lock() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_str = dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let codex_home = dir.path().join("codex-home");
        let locks_dir = codex_home.join("thread-writer-locks");
        std::fs::create_dir_all(&locks_dir).unwrap();
        let attempts_path = dir.path().join("attempts.txt");
        let script = dir.path().join("lock_agent.py");
        let py = r#"import json, os, sys

attempts_path = os.environ["ACP_ATTEMPTS_PATH"]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def bump_attempt():
    n = 0
    if os.path.exists(attempts_path):
        with open(attempts_path, "r", encoding="utf-8") as f:
            n = int((f.read().strip() or "0"))
    n += 1
    with open(attempts_path, "w", encoding="utf-8") as f:
        f.write(str(n))
    return n

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Codex", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": True},
            },
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "shared-codex-sid"}})
    elif method == "session/load":
        sid = params.get("sessionId", "")
        n = bump_attempt()
        if sid == "codex-retry-sid" and n == 1:
            send({
                "jsonrpc": "2.0",
                "id": mid,
                "error": {
                    "code": -32600,
                    "message": "Invalid request: This Codex session is in use by another Codex client",
                },
            })
        else:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": f"Resumed {sid}"}}}})
            send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#;
        std::fs::write(&script, py).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        let mut desc = python_agent("codex", "Codex", &script);
        desc.env.insert(
            "ACP_ATTEMPTS_PATH".into(),
            attempts_path.to_string_lossy().into_owned(),
        );

        // 2A: Sibling idle session holding shared-codex-sid is put to sleep before another session resumes it.
        let (tx_a, mut rx_a) = mpsc::channel(128);
        let (sess_a, _) = mgr
            .create_session_with_descriptor_checked(
                "sibling-a".into(),
                "A".into(),
                cwd_str.clone(),
                desc.clone(),
                String::new(),
                AcpPermissionMode::Ask,
                None,
                None,
                HashMap::new(),
                Some((tx_a, 0)),
                0,
                0,
            )
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx_a.recv()).await
                && decode_event(&msg)["event"]["type"] == "session_ready"
            {
                break;
            }
        }
        assert!(!sess_a.state.lock().unwrap().sleeping);
        assert_eq!(
            sess_a.state.lock().unwrap().acp_session_id.as_deref(),
            Some("shared-codex-sid")
        );

        mgr.release_conflicting_session_for_resume("sibling-b", "codex", "shared-codex-sid")
            .await
            .unwrap();
        assert!(
            sess_a.state.lock().unwrap().sleeping,
            "idle sibling holding target session lock must be put to sleep"
        );
        sess_a.kill().await;

        // 2B: Unlocked lock file after transient active-writer error triggers automatic retry.
        // SAFETY: isolated test sets CODEX_HOME to a temp dir only for this probe and restores it.
        let prev_codex_home = std::env::var_os("CODEX_HOME");
        unsafe { std::env::set_var("CODEX_HOME", &codex_home) };
        let (tx_b, mut rx_b) = mpsc::channel(128);
        let (sess_b, _) = mgr
            .create_session_with_descriptor_checked(
                "retry-b".into(),
                "B".into(),
                cwd_str.clone(),
                desc,
                String::new(),
                AcpPermissionMode::Ask,
                None,
                Some(("codex-retry-sid".into(), false)),
                HashMap::new(),
                Some((tx_b, 0)),
                0,
                0,
            )
            .await
            .unwrap();

        let mut resumed_ok = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(200), rx_b.recv()).await {
                let ev = decode_event(&msg)["event"].clone();
                if ev["type"] == "user_message" && ev["text"] == "Resumed codex-retry-sid" {
                    resumed_ok = true;
                }
                if ev["type"] == "session_ready" {
                    break;
                }
            }
        }
        match prev_codex_home {
            Some(v) => unsafe { std::env::set_var("CODEX_HOME", v) },
            None => unsafe { std::env::remove_var("CODEX_HOME") },
        }
        assert!(resumed_ok, "transient codex active-writer lock must retry and replay history");
        assert_eq!(std::fs::read_to_string(&attempts_path).unwrap().trim(), "2");
        sess_b.kill().await;
    }

#[test]
fn commit_loaded_session_syncs_agent_title_into_catalog_snapshot_and_ready_event() {
    let mut st = SessionState {
        ready_event: Some(json!({ "type": "session_ready", "acp_session_id": "old-sid" })),
        ..Default::default()
    };
    let extra = HashMap::new();
    let identity = SessionIdentity {
        id: "omt-sid-1",
        name: "Initial OMT Name",
        agent_id: "codex",
        agent_name: "Codex",
        extra_env: &extra,
    };
    assert_eq!(st.catalog_snapshot(identity).synced_name_rev, 0);

    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "agent-sid-2".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({}),
        replayed_events: Vec::new(),
        was_fork: true,
        preserve_history: false,
        fork_parent: None,
        silent: false,
        new_epoch: "ep-1".into(),
        synced_name: Some("Agent History Title".into()),
    });

    let snap = st.catalog_snapshot(identity);
    assert_eq!(snap.name, "Agent History Title");
    assert_eq!(snap.synced_name_rev, 1);
    assert_eq!(
        st.ready_event.as_ref().unwrap()["session_name"],
        json!("Agent History Title")
    );
    assert_eq!(
        st.last_agent_synced_name.as_deref(),
        Some("Agent History Title")
    );
}

#[test]
fn commit_loaded_session_uses_recovered_timestamps_and_marks_unknown_without_load_time() {
    let mut st = SessionState::default();
    let mut known_user = json!({
        "type": "user_message",
        "turn_id": "replay-1",
        "text": "hello",
        "replayed": true,
    });
    crate::acp_history_replay::stamp_replay_event_ts(&mut known_user, 1_755_437_205_365);
    let unknown_assistant = json!({
        "type": "agent_message_chunk",
        "turn_id": "replay-1",
        "text": "reply without timestamp",
        "replayed": true,
    });

    let before = now_ms();
    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "agent-sid-ts".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({}),
        replayed_events: vec![known_user, unknown_assistant],
        was_fork: false,
        preserve_history: false,
        fork_parent: None,
        silent: false,
        new_epoch: "ep-ts".into(),
        synced_name: None,
    });

    assert_eq!(st.history.len(), 3);
    let (w_user, _) = &st.history[0];
    let (w_asst, _) = &st.history[1];
    let (w_notice, _) = &st.history[2];

    assert_eq!(w_user.ts, 1_755_437_205_365);
    assert_eq!(w_user.event["created_at_ms"], json!(1_755_437_205_365u64));
    assert!(w_user.event.get("_replay_ts_ms").is_none());
    assert!(w_user.event.get("timestamp_unknown").is_none());

    assert_eq!(w_asst.ts, 0, "unknown replay timestamp must not fabricate load time");
    assert_eq!(w_asst.event["timestamp_unknown"], json!(true));

    assert_eq!(w_notice.event["type"], json!("system_notice"));
    assert!(w_notice.ts >= before, "system_notice keeps actual load timestamp");
}
