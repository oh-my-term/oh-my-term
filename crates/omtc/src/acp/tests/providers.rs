use super::*;

#[test]
fn antigravity_proxy_projects_only_model_options() {
    let mut reply = json!({"result":{
        "models":{"currentModelId":"gemini-internal"},
        "configOptions":[
            {"category":"model","currentValue":"gemini-internal"},
            {"category":"mode","currentValue":"plan"}
        ]
    }});
    project_routed_model(&mut reply, "provider-model");
    let result = &reply["result"];
    assert_eq!(result["models"]["currentModelId"], "provider-model");
    assert_eq!(result["configOptions"][0]["options"][0]["value"], "provider-model");
    assert_eq!(result["configOptions"][1]["currentValue"], "plan");
    let mut update = json!({"params":{"update":{"configOptions":[{"id":"model"}]}}});
    project_routed_model(&mut update, "provider-model");
    assert_eq!(update["params"]["update"]["configOptions"][0]["currentValue"], "provider-model");
}

#[tokio::test]
#[ignore = "requires isolated HOME with a test provider and a local Claude Code ACP entrypoint"]
async fn real_claude_switch_before_first_prompt() {
    let entry = std::env::var("OMT_TEST_CLAUDE_ACP_JS").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(AcpManager::new(None));
    let desc = AcpAgentDescriptor {
        id: "claude".into(),
        name: "Claude Code".into(),
        command: "node".into(),
        args: vec![entry],
        env: HashMap::from([
            ("CLAUDE_CONFIG_DIR".into(), dir.path().join("config").display().to_string()),
            ("ANTHROPIC_BASE_URL".into(), "http://127.0.0.1:1".into()),
            ("ANTHROPIC_API_KEY".into(), "test-only".into()),
        ]),
        available: true,
        source: "custom".into(),
        install_hint: String::new(),
    };
    let (sess, _tx, mut rx) = spawn_test_acp_ready(&mgr, "real", dir.path().to_str().unwrap(), desc).await;
    for target in [Some("test-claude".to_string()), None] {
        if target.is_none() { sess.sleep_idle().await; }
        let old = sess.state.lock().unwrap().acp_session_id.clone().unwrap();
        assert!(sess.try_preclaim_provider_switch());
        sess.switch_provider(target.clone()).await;
        while let Ok(msg) = rx.try_recv() {
            let ev = decode_event(&msg);
            assert_ne!(ev["event"]["type"], "turn_error", "{}", ev["event"]["message"]);
        }
        let st = sess.state.lock().unwrap();
        assert_eq!(st.provider_id, target);
        assert!(!st.sleeping && st.acp_session_id.as_ref().unwrap() != &old);
        if target.is_some() {
            assert!(st.active_lease.is_some());
            assert_eq!(st.selected_model_id.as_deref(), Some("glm-5.3-flash[1m]"));
        }
    }
    sess.kill().await;
}

    const UNPROMPTED_AGENT: &str = r#"
import json,sys,uuid,os
for line in sys.stdin:
    req=json.loads(line)
    if "id" not in req: continue
    method=req["method"]
    params=req.get("params", {})
    reply={"jsonrpc":"2.0","id":req["id"],"result":{}}
    if method=="initialize":
        reply["result"]={"protocolVersion":1,"agentCapabilities":{"loadSession":True}}
    elif method=="session/new":
        reply["result"]={"sessionId":str(uuid.uuid4())}
    elif method=="session/prompt":
        with open("transcript","w") as f: f.write(params["sessionId"])
        reply["result"]={"stopReason":"end_turn"}
    elif method=="session/load":
        if not os.path.exists("transcript") or open("transcript").read()!=params["sessionId"]:
            del reply["result"]
            reply["error"]={"code":-32603,"message":"Internal error","data":{"details":"Session not found"}}
    print(json.dumps(reply),flush=True)
"#;

    #[tokio::test]
    async fn new_session_replaces_only_the_agent_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("agent.py");
        std::fs::write(&script, UNPROMPTED_AGENT).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        let (sess, tx, mut rx) = spawn_test_acp_ready(
            &mgr, "same", dir.path().to_str().unwrap(), python_agent("qoder", "Qoder", &script),
        ).await;
        wait_test_acp_idle(&sess).await;
        sess.submit_prompt("old".into(), vec![], None, None).await;
        wait_test_acp_idle(&sess).await;
        let current = || {
            let st = sess.state.lock().unwrap();
            (st.acp_session_id.clone().unwrap(), st.history_epoch.clone())
        };
        let before = current();
        let cmd = r#"{"op":"new_session"}"#;
        sess.state.lock().unwrap().turn_active = true;
        mgr.handle_input("same", cmd, &tx).await;
        assert_eq!(current(), before);
        sess.state.lock().unwrap().turn_active = false;
        mgr.handle_input("same", cmd, &tx).await;
        while recv_event(&mut rx).await["event"]["type"] != "resync_required" {}
        let after = current();
        assert_ne!(before.0, after.0);
        assert_ne!(before.1, after.1);
        assert!(Arc::ptr_eq(&mgr.get_session("same").unwrap(), &sess));
        {
            let st = sess.state.lock().unwrap();
            assert!(st.unprompted_local);
            assert!(st.history.is_empty());
            assert_eq!(st.agent_state, "idle");
        }
        let previous = || sess.state.lock().unwrap().previous_conversation.clone();
        assert_eq!(previous().unwrap().session_id, before.0);
        mgr.handle_input("same", cmd, &tx).await;
        assert_eq!(previous().unwrap().session_id, before.0);
        let load = |id: &str| json!({"op":"load_session", "session_id": id}).to_string();
        mgr.handle_input("same", &load("missing"), &tx).await;
        assert_eq!(previous().unwrap().session_id, before.0);
        mgr.handle_input("same", &load(&before.0), &tx).await;
        assert_eq!(current().0, before.0);
        assert!(previous().is_none());
        mgr.handle_input("same", cmd, &tx).await;
        let after = current();
        sess.submit_prompt("new".into(), vec![], None, None).await;
        wait_test_acp_idle(&sess).await;
        assert!(previous().is_none());
        assert_eq!(std::fs::read_to_string(dir.path().join("transcript")).unwrap(), after.0);
        sess.sleep_idle().await;
        std::fs::write(&script, UNPROMPTED_AGENT.replace("str(uuid.uuid4())", &format!("{:?}", after.0))).unwrap();
        mgr.handle_input("same", cmd, &tx).await;
        assert_eq!(current(), after);
        {
            let st = sess.state.lock().unwrap();
            assert!(st.sleeping && !st.provider_switching);
            assert!(st.history.iter().any(|(ev, _)| ev.event["type"] == "user_message"));
        }
        sess.kill().await;
    }

    #[tokio::test]
    async fn claude_switch_recreates_only_before_first_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("claude.py");
        std::fs::write(&script, UNPROMPTED_AGENT).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        let desc = python_agent("claude", "Claude Code", &script);
        let (tx, mut rx) = mpsc::channel(128);
        let (recovered, _) = mgr.create_session_with_descriptor_checked(
            "missing".into(), "missing".into(), dir.path().to_str().unwrap().into(),
            desc.clone(), String::new(), AcpPermissionMode::Ask, None,
            Some(("unavailable".into(), false)), HashMap::new(), Some((tx, 0)), 0, 0,
        ).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(msg) = rx.recv().await {
                let v = decode_event(&msg);
                if v["event"]["reason"] == "missing_history" { return; }
            }
            panic!("no missing history notice");
        }).await.unwrap();
        wait_test_acp_idle(&recovered).await;
        assert!(recovered.state.lock().unwrap().unprompted_local);
        assert!(!dir.path().join("transcript").exists());
        recovered.kill().await;
        let (tx, mut rx) = mpsc::channel(128);
        let (guarded, _) = mgr.create_session_with_descriptor_checked(
            "guarded".into(), "guarded".into(), dir.path().to_str().unwrap().into(),
            desc.clone(), "must not run".into(), AcpPermissionMode::Ask, None,
            Some(("unavailable".into(), false)), HashMap::new(), Some((tx, 0)), 0, 0,
        ).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(msg) = rx.recv().await {
                let v = decode_event(&msg);
                if v["event"]["type"] == "turn_error" {
                    assert!(v["event"]["message"].as_str().unwrap().contains("initial prompt not sent"));
                    return;
                }
            }
            panic!("missing initial prompt rejection");
        }).await.unwrap();
        guarded.kill().await;
        assert!(!dir.path().join("transcript").exists());
        check_unprompted_switch(&mgr, &dir, desc).await;
    }

    #[tokio::test]
    async fn qoder_switch_recreates_only_before_first_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("qoder.py");
        std::fs::write(&script, UNPROMPTED_AGENT).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        check_unprompted_switch(&mgr, &dir, python_agent("qoder", "Qoder", &script)).await;
    }

    #[tokio::test]
    async fn pi_switch_recreates_only_before_first_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("pi.py");
        std::fs::write(&script, UNPROMPTED_AGENT).unwrap();
        let mgr = Arc::new(AcpManager::new(None));
        check_unprompted_switch(&mgr, &dir, python_agent("pi", "Pi", &script)).await;
    }

    async fn check_unprompted_switch(mgr: &Arc<AcpManager>, dir: &tempfile::TempDir, desc: AcpAgentDescriptor) {
        let (sess, _tx, _rx) = spawn_test_acp_ready(mgr, "blank", dir.path().to_str().unwrap(), desc).await;
        wait_test_acp_idle(&sess).await;
        let sid = || sess.state.lock().unwrap().acp_session_id.clone().unwrap();
        for sleeping in [false, true] {
            let before = sid();
            if sleeping { sess.sleep_idle().await; }
            sess.state.lock().unwrap().provider_id = Some("previous".into());
            assert!(sess.try_preclaim_provider_switch());
            sess.switch_provider(None).await;
            {
                let st = sess.state.lock().unwrap();
                let mut statuses = st.history.iter().rev()
                    .map(|(ev, _)| &ev.event)
                    .filter(|ev| ev["type"] == "agent_status");
                assert_eq!(statuses.next().unwrap()["state"], "idle");
                let switching = statuses.next().unwrap();
                assert_eq!(switching["state"], "resuming");
                assert_eq!(switching["reason"], "provider_switch");
            }
            assert_ne!(sid(), before);
            assert!(sess.state.lock().unwrap().provider_id.is_none());
        }
        let original = sid();
        sess.submit_prompt("hello".into(), vec![], None, None).await;
        wait_test_acp_idle(&sess).await;
        assert_eq!(std::fs::read_to_string(dir.path().join("transcript")).unwrap(), original);
        sess.state.lock().unwrap().provider_id = Some("previous".into());
        assert!(sess.try_preclaim_provider_switch());
        sess.switch_provider(None).await;
        assert_eq!(sid(), original);
        assert!(sess.state.lock().unwrap().provider_id.is_none());
        sess.sleep_idle().await;
        std::fs::remove_file(dir.path().join("transcript")).unwrap();
        assert!(sess.ensure_awake().await.unwrap_err().contains("Session not found"));
        assert_eq!(sid(), original);
        sess.kill().await;
    }

#[tokio::test]
async fn provider_switch_while_sleeping_does_not_commit_a_failed_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let rec = PersistedAcpSession {
        v: 1,
        id: "acp-provider-sleep".into(),
        name: "sleep".into(),
        agent_id: "unavailable-test-agent".into(),
        agent_name: "Unavailable".into(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        permission_mode: "ask".into(),
        acp_session_id: Some("sid-sleep".into()),
        supports_load_session: true,
        provider_id: Some("original".into()),
        selected_model_id: Some("original-model".into()),
        history_epoch: "ep-sleep".into(),
        next_seq: 1,
        next_turn_id: 1,
        next_perm_id: 1,
        next_queue_id: 1,
        ..Default::default()
    };
    let path = persisted_session_path(tmp.path(), &rec.id);
    std::fs::write(&path, serde_json::to_vec(&rec).unwrap()).unwrap();
    let mgr = AcpManager::new_with_store_dir(tmp.path().to_owned());
    let sess = mgr.get_session(&rec.id).unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    sess.subscribe_and_replay(tx, 0);
    while recv_event(&mut rx).await["event"]["type"] != "snapshot_end" {}
    assert!(sess.try_preclaim_provider_switch());
    sess.switch_provider(None).await;
    loop {
        let ev = recv_event(&mut rx).await;
        assert_ne!(ev["event"]["type"], "provider_update");
        if ev["event"]["type"] == "turn_error" {
            break;
        }
    }
    let st = sess.state.lock().unwrap();
    assert!(st.sleeping && !st.provider_switching);
    assert_eq!(st.provider_id, rec.provider_id);
    assert_eq!(st.selected_model_id, rec.selected_model_id);
    let saved: PersistedAcpSession = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved.provider_id, rec.provider_id);
    assert_eq!(saved.selected_model_id, rec.selected_model_id);
}

#[tokio::test]
async fn set_model_while_sleeping_persists_without_waking() {
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("acp-sessions");
    std::fs::create_dir_all(&store_dir).unwrap();
    let rec = PersistedAcpSession {
        v: 1,
        id: "acp-model-sleep".into(),
        name: "sleep".into(),
        agent_id: "fake".into(),
        agent_name: "Fake".into(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        permission_mode: "ask".into(),
        acp_session_id: Some("sid-sleep".into()),
        supports_load_session: true,
        latest_models: Some(json!({ "currentModelId": "old-model", "availableModels": [] })),
        selected_model_id: Some("old-model".into()),
        history_epoch: "ep-sleep".into(),
        next_seq: 1,
        next_turn_id: 1,
        next_perm_id: 1,
        next_queue_id: 1,
        ..Default::default()
    };
    std::fs::write(
        persisted_session_path(&store_dir, "acp-model-sleep"),
        serde_json::to_vec(&rec).unwrap(),
    )
    .unwrap();
    let mgr = AcpManager::new_with_store_dir(store_dir.clone());
    let sess = mgr.get_session("acp-model-sleep").unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    sess.subscribe_and_replay(tx.clone(), 0);
    while recv_event(&mut rx).await["event"]["type"] != "snapshot_end" {}
    let cmd = json!({ "op": "set_model", "model_id": "deepseek-reasoner" }).to_string();
    assert!(mgr.handle_input(&sess.id, &cmd, &tx).await);
    {
        let st = sess.state.lock().unwrap();
        assert!(st.sleeping, "must remain sleeping after offline model change");
        assert_eq!(st.selected_model_id.as_deref(), Some("old-model"));
        assert_eq!(st.pending_model_id.as_deref(), Some("deepseek-reasoner"));
    }
    let reloaded = AcpManager::new_with_store_dir(store_dir);
    let sess2 = reloaded.get_session("acp-model-sleep").unwrap();
    assert_eq!(
        sess2.state.lock().unwrap().pending_model_id.as_deref(),
        Some("deepseek-reasoner")
    );
}

#[test]
fn usage_merge_keeps_context_used_distinct_from_turn_delta_and_dedups_turns() {
    let mut st = SessionState {
        next_seq: 1,
        history_epoch: "ep".into(),
        permission_mode: AcpPermissionMode::Ask,
        agent_state: "idle".into(),
        running: true,
        child_gen: 1,
        ..Default::default()
    };
    let u1 = st
        .merge_usage_payload(&json!({ "used": 32000, "size": 200000 }), false, None)
        .unwrap();
    assert_eq!(u1["used"], 32000);
    assert_eq!(u1["size"], 200000);
    assert!(u1["session_total_tokens"].is_null());

    // Turn completion delta of 500 tokens must NOT overwrite context `used` (32000).
    let u2 = st
        .merge_usage_payload(
            &json!({ "inputTokens": 300, "outputTokens": 200, "totalTokens": 500 }),
            true,
            Some("t-1"),
        )
        .unwrap();
    assert_eq!(u2["used"], 32000);
    assert_eq!(u2["total_tokens"], 500);
    assert_eq!(u2["session_total_tokens"], 500);

    // Duplicate accumulation for same turn_id must be ignored.
    let u3 = st
        .merge_usage_payload(
            &json!({ "inputTokens": 300, "outputTokens": 200, "totalTokens": 500 }),
            true,
            Some("t-1"),
        )
        .unwrap();
    assert_eq!(u3["session_total_tokens"], 500);

    // Next turn accumulates cleanly.
    let u4 = st
        .merge_usage_payload(
            &json!({ "inputTokens": 400, "outputTokens": 100, "totalTokens": 500 }),
            true,
            Some("t-2"),
        )
        .unwrap();
    assert_eq!(u4["used"], 32000);
    assert_eq!(u4["session_total_tokens"], 1000);
}

#[test]
fn late_startup_error_keeps_final_exit_status() {
    let mut st = SessionState {
        exit_emitted: true,
        agent_state: "exited".into(),
        ..Default::default()
    };
    assert!(st.record_startup_error(json!({"type":"turn_error", "dependency_issue":"npx"})));
    assert_eq!(st.agent_state, "exited");
    assert_eq!(st.history.len(), 1);
}

#[test]
fn classify_startup_auth_issue_distinguishes_qoder_and_other_agents() {
    assert_eq!(
        classify_startup_auth_issue(
            "qoder",
            true,
            "ACP 'session/new' error: Authentication required: Authentication is required."
        ),
        Some("qoder_login_with_provider")
    );
    assert_eq!(
        classify_startup_auth_issue(
            "qoder",
            false,
            "ACP 'session/new' error: Authentication required: Authentication is required."
        ),
        Some("qoder_login")
    );
    assert_eq!(
        classify_startup_auth_issue(
            "qoder",
            true,
            "ACP 'session/prompt' error: Unauthorized: token expired, please use qodercli login"
        ),
        Some("qoder_login_with_provider")
    );
    assert_eq!(
        classify_startup_auth_issue(
            "qoder",
            false,
            "ACP 'session/prompt' error: You've reached your credit usage limit. Please upgrade your subscription plan."
        ),
        None
    );
    assert_eq!(
        classify_startup_auth_issue("claude", false, "ACP 'session/new' error: Not logged in"),
        Some("agent_login")
    );
    assert_eq!(
        classify_startup_auth_issue(
            "claude",
            false,
            "ACP 'session/prompt' error: Internal error: Failed to authenticate: OAuth session expired and could not be refreshed"
        ),
        Some("agent_login")
    );
    assert_eq!(
        classify_startup_auth_issue(
            "claude",
            true,
            "ACP 'session/prompt' error: Internal error: Failed to authenticate: invalid api key"
        ),
        None
    );
    assert_eq!(
        classify_startup_auth_issue("codex", false, "ACP request 'initialize' timed out"),
        None
    );
}

#[test]
fn stderr_classifier_returns_only_safe_categories() {
    for line in ["npm error code ETARGET", "npm error notarget No matching version found for example@1.0.0."] {
        assert_eq!(classify_stderr_line(line), Some("npm_version_unavailable"));
    }
    assert_eq!(
        classify_stderr_line("Error: Cannot find package '/private/node_modules/ajv/index.js'"),
        Some("missing_optional_dependency")
    );
    assert_eq!(
        classify_stderr_line("Error: Cannot find module '@openai/codex-linux-x64' secret=sk-123"),
        Some("missing_optional_dependency")
    );
    assert_eq!(
        classify_stderr_line("HTTP 401 Unauthorized Bearer sk-live-secret"),
        Some("auth_failed")
    );
    assert_eq!(
        classify_stderr_line("Error: ENOSPC: System limit for number of file watchers reached, watch '/private/path'"),
        Some("fs_watcher_limit")
    );
    assert_eq!(
        classify_stderr_line("Error: EMFILE: too many open files, open '/private/secret'"),
        Some("open_files_limit")
    );
    assert_eq!(
        classify_stderr_line("FATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory"),
        Some("out_of_memory")
    );
    assert_eq!(classify_stderr_line("random debug output with token=abc"), None);
}

#[test]
fn format_acp_rpc_error_message_preserves_data_details_without_duplication() {
    assert_eq!(
        session::format_acp_rpc_error_message(&json!({
            "code": -32603,
            "message": "Internal error",
            "data": { "details": "Claude Code process exited with code 1" }
        })),
        "Internal error: Claude Code process exited with code 1"
    );
    assert_eq!(
        session::format_acp_rpc_error_message(&json!({
            "code": -32603,
            "message": "Internal error",
            "data": { "error": { "message": "503 Service Unavailable" } }
        })),
        "Internal error: 503 Service Unavailable"
    );
    assert_eq!(
        session::format_acp_rpc_error_message(&json!({
            "code": -32603,
            "message": "Internal error",
            "data": "Authentication required"
        })),
        "Internal error: Authentication required"
    );
    assert_eq!(
        session::format_acp_rpc_error_message(&json!({
            "code": -32603,
            "message": "Internal error: Not logged in",
            "data": { "details": "Not logged in" }
        })),
        "Internal error: Not logged in"
    );
    assert_eq!(
        session::format_acp_rpc_error_message(&json!({
            "code": -32603,
            "message": "Internal error",
            "data": {}
        })),
        "Internal error"
    );
    let collapsed = session::format_acp_rpc_error_message(&json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "first line\n   second\tline" }
    }));
    assert_eq!(collapsed, "Internal error: first line second line");
    assert_eq!(
        classify_startup_auth_issue(
            "claude",
            false,
            &format!(
                "ACP 'session/new' error: {}",
                session::format_acp_rpc_error_message(&json!({
                    "code": -32603,
                    "message": "Internal error",
                    "data": { "details": "Failed to authenticate: OAuth session expired and could not be refreshed" }
                }))
            )
        ),
        Some("agent_login")
    );
}

#[tokio::test]
async fn session_new_internal_error_surfaces_data_details_in_turn_error() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude_err_details.py");
    std::fs::write(
        &script,
        r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req:
        continue
    method = req["method"]
    reply = {"jsonrpc": "2.0", "id": req["id"]}
    if method == "initialize":
        reply["result"] = {"protocolVersion": 1, "agentCapabilities": {}, "agentInfo": {"name": "Claude Code", "version": "0.16.2"}}
    elif method == "session/new":
        reply["error"] = {
            "code": -32603,
            "message": "Internal error",
            "data": {"details": "Claude Code process exited with code 1"},
        }
    print(json.dumps(reply), flush=True)
"#,
    )
    .unwrap();
    let mgr = Arc::new(AcpManager::new_with_store_dir(dir.path().join("sessions")));
    let (tx, mut rx) = mpsc::channel(64);
    let _session = mgr
        .create_session_with_descriptor(
            "claude-err".into(),
            "Claude Code".into(),
            dir.path().to_string_lossy().into_owned(),
            python_agent("claude", "Claude Code", &script),
            String::new(),
            HashMap::new(),
            Some(tx),
        )
        .await
        .unwrap();
    let event = wait_for_wake_event(&mut rx, "claude", "session/new internal error", |e| {
        e["type"] == "turn_error"
    })
    .await;
    assert_eq!(
        event["message"],
        "ACP 'session/new' error: Internal error: Claude Code process exited with code 1"
    );
}

#[test]
fn a_sleeping_proxy_agent_rejects_models_it_cannot_restore() {
    let mut state = SessionState {
        provider_id: Some("test-provider".into()),
        selected_model_id: Some("omt-proxy/configured".into()),
        sleeping: true,
        ..Default::default()
    };
    assert!(
        state
            .proxy_catalog_model_error("pi", "omt-proxy/configured")
            .is_none()
    );
    assert!(
        state
            .proxy_catalog_model_error("pi", "omt-proxy/unavailable")
            .is_some()
    );
    assert!(
        state
            .proxy_catalog_model_error("opencode", "another-provider/model")
            .is_some()
    );
    assert!(
        state
            .proxy_catalog_model_error("claude", "another-provider/model")
            .is_none()
    );
    state.provider_id = None;
    assert!(
        state
            .proxy_catalog_model_error("pi", "another-provider/model")
            .is_none()
    );
}

#[test]
fn wake_permission_evidence_survives_omitted_or_unrelated_config() {
    let prior_modes = json!({"modes": [{"id": "bypassPermissions"}, {"id": "default"}]});
    let native = json!([{
        "id": "permissions", "category": "mode", "currentValue": "bypassPermissions",
        "options": [{"value": "bypassPermissions"}, {"value": "default"}],
    }]);
    let model = json!([{"id": "model", "category": "model", "currentValue": "loaded"}]);
    for (ready, saved, incoming, expected) in [
        (Some(prior_modes.clone()), None, json!({}), Some((None, "default"))),
        (Some(prior_modes.clone()), None, json!({"configOptions": []}), Some((None, "default"))),
        (Some(prior_modes.clone()), None, json!({"configOptions": model}), Some((None, "default"))),
        (Some(prior_modes), None, json!({"modes": {"availableModes": []}}), None),
        (None, Some(native.clone()), json!({"configOptions": model}), None),
        (None, Some(native.clone()), json!({}), Some((Some("permissions"), "default"))),
        (None, None, json!({"configOptions": native}), Some((Some("permissions"), "default"))),
    ] {
        let mut st = SessionState {
            permission_mode: AcpPermissionMode::Yolo,
            pending_downgrade_mode: Some(AcpPermissionMode::Ask),
            resuming: true,
            sleeping: true,
            ready_event: ready,
            latest_config_options: saved.clone(),
            acp_session_id: Some("existing".into()),
            ..Default::default()
        };
        st.record_agent_settings("claude", &incoming, Some(&SettingsReply::Open));
        let plan = st.plan_mode_restore("claude", &incoming, true);
        assert_eq!(plan.native.as_ref().map(|(id, mode)| (id.as_deref(), mode.as_str())), expected);
        assert!(st.commit_resume_settings("claude", &plan, &incoming).is_err());
        assert_eq!(st.latest_config_options, saved);
        assert_eq!(st.permission_mode, AcpPermissionMode::Yolo);
    }
}

    #[cfg(unix)]
    #[tokio::test]
    async fn wake_observes_child_settings_and_keeps_unreleased_prompts() {
        for case in [
            "only-wide", "conflict", "late-mode", "legacy-mode",
            "model-update", "empty-model", "missing-model", "legacy-model", "startup-empty", "startup-first", "omitted-config", "failed-config",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("adapter.py");
            std::fs::write(dir.path().join("case"), case).unwrap();
            std::fs::write(
                &script,
                r#"import json, sys, time
from pathlib import Path
root = Path(__file__).parent
case = (root / "case").read_text()
sid = "restored-session"

def send(*messages):
    sys.stdout.write("".join(json.dumps({"jsonrpc": "2.0", **msg}) + "\n" for msg in messages))
    sys.stdout.flush()

def update(kind, **data):
    return {"method": "session/update", "params": {
        "sessionId": sid, "update": {"sessionUpdate": kind, **data},
    }}

def modes(mode, *available):
    return {"currentModeId": mode, "availableModes": [{"id": m} for m in available]}

def picker(value):
    return {"id": "picker", "category": "model", "currentValue": value}

def gate():
    (root / "waiting").touch()
    while not (root / "release").exists():
        time.sleep(0.005)

for line in sys.stdin:
    msg = json.loads(line)
    method = msg["method"]
    params = msg.get("params", {})
    mid = msg.get("id")
    def answer(result, *updates):
        send({"id": mid, "result": result}, *updates)
    with (root / "methods").open("a") as f:
        f.write(method + "\n")
    if method == "initialize":
        answer({"protocolVersion": 1, "agentCapabilities": {"loadSession": True}})
    elif method == "session/new":
        opening = {"sessionId": sid}
        if case in ("only-wide", "late-mode"):
            opening["modes"] = modes("default", "default", "bypassPermissions")
        elif case in ("conflict", "legacy-mode", "startup-empty", "startup-first"):
            opening["modes"] = modes("bypassPermissions", "default", "bypassPermissions")
        if case not in ("only-wide", "late-mode", "legacy-mode", "startup-empty", "startup-first"):
            opening["models"] = {"currentModelId": "wanted"}
        if case in ("omitted-config", "failed-config"):
            opening["models"]["availableModels"] = [{"modelId": "wanted", "name": "Original model"}]
            opening["configOptions"] = [{"id": "tone", "currentValue": "original"}]
        answer(opening)
    elif method == "session/load":
        assert params["sessionId"] == sid
        if case == "only-wide":
            answer({"modes": modes("bypassPermissions", "bypassPermissions")})
        elif case == "late-mode":
            answer({"modes": modes("default", "default", "bypassPermissions")})
            gate()
            send(update("current_mode_update", currentModeId="bypassPermissions"))
        elif case == "legacy-mode":
            answer({"modes": modes("bypassPermissions", "default", "bypassPermissions")})
        elif case == "legacy-model":
            answer({"models": {"currentModelId": "loaded"}})
        elif case == "omitted-config":
            gate()
            answer({})
        elif case == "failed-config":
            send(update("config_option_update", configOptions=[picker("failed generation")]),
                 {"id": mid, "error": {"code": -1, "message": "expected load failure"}})
        else:
            result = {"configOptions": [picker("loaded")], "models": {"currentModelId": "loaded"}}
            if case == "conflict":
                result["modes"] = modes("bypassPermissions", "default", "bypassPermissions")
            answer(result)
    elif method == "session/set_mode":
        assert params["modeId"] == "default"
        gate()
        answer({})
    elif method == "session/set_model":
        assert case in ("legacy-model", "omitted-config") and params["modelId"] == "wanted"
        answer({})
    elif method == "session/set_config_option":
        assert params["configId"] == "picker" and params["value"] == "wanted"
        if case == "conflict":
            answer({"configOptions": [picker("wanted"), {
                "id": "mode", "category": "mode", "currentValue": "bypassPermissions",
            }]})
        elif case == "model-update":
            answer({"configOptions": [picker("wanted")]},
                   update("current_model_update", currentModelId="changed"))
        elif case == "empty-model":
            answer({})
        elif case == "missing-model":
            answer({"configOptions": [{"id": "tone", "currentValue": "brief"}]})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        with (root / "prompts").open("a") as f:
            f.write(text + "\n")
        answer({"stopReason": "end_turn"})
"#,
            )
            .unwrap();

            let store = dir.path().join("sessions");
            let mgr = Arc::new(AcpManager::new_with_store_dir(store.clone()));
            let (tx, mut rx) = mpsc::channel(128);
            let initial = if matches!(case, "conflict" | "legacy-mode") {
                AcpPermissionMode::Yolo
            } else {
                AcpPermissionMode::Ask
            };
            let (session, _) = mgr
                .create_session_with_descriptor_checked(
                    "wake-settings".into(),
                    "Wake settings".into(),
                    dir.path().to_string_lossy().into_owned(),
                    python_agent("wake-settings-test", "Wake settings test adapter", &script),
                    if case == "startup-first" { "first".into() } else { String::new() },
                    initial,
                    None,
                    None,
                    HashMap::new(),
                    Some((tx.clone(), 0)),
                    0,
                    0,
                )
                .await
                .unwrap();
            if !case.starts_with("startup-") {
                wait_for_wake_event(&mut rx, case, "initial idle", |ev| ev["state"] == "idle").await;
            }
            let record = || {
                serde_json::from_slice::<PersistedAcpSession>(
                    &std::fs::read(persisted_session_path(&store, &session.id)).unwrap(),
                )
                .unwrap()
            };
            let wait_for_gate = async {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while !dir.path().join("waiting").exists() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("{case}: adapter did not reach the reply barrier"));
            };
            let submit = || async {
                let input = json!({"op": "prompt", "text": "queued during wake"});
                assert!(mgr.handle_input(&session.id, &input.to_string(), &tx).await);
            };
            match case {
                "startup-empty" | "startup-first" => {
                    wait_for_gate.await;
                    submit().await;
                    let input = json!({"op": "prompt", "text": "cancelled before confirmation"});
                    assert!(mgr.handle_input(&session.id, &input.to_string(), &tx).await);
                    let queue = record().queued_prompts;
                    assert_eq!(queue.len(), 2);
                    let cancel = json!({"op": "cancel_queued", "queue_id": queue[1].queue_id});
                    assert!(mgr.handle_input(&session.id, &cancel.to_string(), &tx).await);
                    let input = json!({"op": "prompt", "text": "second"});
                    assert!(mgr.handle_input(&session.id, &input.to_string(), &tx).await);
                    std::fs::write(dir.path().join("release"), "").unwrap();
                    // Consecutive waiting normal user prompts are auto-merged into
                    // a single turn on drain while preserving order and excluding
                    // the cancelled entry.
                    wait_for_wake_event(&mut rx, case, "initial queue turn completion", |ev| ev["type"] == "turn_done").await;
                    let sent = std::fs::read_to_string(dir.path().join("prompts")).unwrap();
                    let expected = if case == "startup-first" {
                        "first\n\nqueued during wake\n\nsecond\n"
                    } else {
                        "queued during wake\n\nsecond\n"
                    };
                    assert_eq!(sent, expected, "{case}");
                    assert!(record().queued_prompts.is_empty());
                    mgr.shutdown_all().await;
                    continue;
                }
                "only-wide" => {
                    session.sleep_idle().await;
                    submit().await;
                    assert!(mgr.handle_input(
                        &session.id,
                        r#"{"op":"prompt","text":"second queued prompt"}"#,
                        &tx,
                    ).await);
                    let ev = wait_for_wake_event(&mut rx, case, "wake error", |ev| {
                        ev["type"] == "turn_error"
                    }).await;
                    assert!(ev["message"].as_str().unwrap().contains("permission mode"));
                    let queue = record().queued_prompts;
                    assert_eq!(queue.len(), 2);
                    assert_eq!(queue[0].text, "queued during wake");
                    assert_eq!(queue[1].text, "second queued prompt");
                }
                "conflict" | "legacy-mode" => {
                    let restart = {
                        let session = session.clone();
                        tokio::spawn(async move {
                            session.restart_with_mode_and_continue(AcpPermissionMode::Ask, Some("continue".into())).await;
                        })
                    };
                    wait_for_gate.await;
                    let (tx2, mut rx2) = mpsc::channel(128);
                    session.subscribe_and_replay(tx2, 0);
                    let viewer_snapshot = wait_for_wake_event(&mut rx2, case, "second viewer snapshot", |ev| {
                        ev["type"] == "snapshot_begin"
                    }).await;
                    assert_eq!(viewer_snapshot["permission_mode"], "yolo", "{case}");
                    submit().await;
                    assert_eq!(record().permission_mode, "yolo");
                    let reserved = record().queued_prompts;
                    assert_eq!(reserved[0].text, "continue");
                    assert_eq!(reserved[1].text, "queued during wake");
                    std::fs::write(dir.path().join("release"), "").unwrap();
                    restart.await.unwrap();
                    if case == "legacy-mode" {
                        for name in ["continue completion", "queued prompt completion"] {
                            wait_for_wake_event(&mut rx, case, name, |ev| ev["type"] == "turn_done").await;
                        }
                        assert_eq!(record().permission_mode, "ask");
                        assert!(record().queued_prompts.is_empty());
                        assert_eq!(
                            std::fs::read_to_string(dir.path().join("prompts")).unwrap(),
                            "continue\nqueued during wake\n",
                        );
                    } else {
                        assert_eq!(record().permission_mode, "yolo");
                        assert_eq!(record().selected_model_id.as_deref(), Some("wanted"));
                        let reserved = record().queued_prompts;
                        assert_eq!(reserved[0].text, "continue");
                        assert_eq!(reserved[1].text, "queued during wake");
                    }
                }
                "late-mode" => {
                    session.sleep_idle().await;
                    session.ensure_awake().await.unwrap();
                    wait_for_gate.await;
                    std::fs::write(dir.path().join("release"), "").unwrap();
                    wait_for_wake_event(&mut rx, case, "permission restart required", |ev| {
                        ev["type"] == "permission_mode_restart_required"
                    }).await;
                    submit().await;
                    assert_eq!(record().queued_prompts[0].text, "queued during wake");
                }
                "omitted-config" | "failed-config" => {
                    let saved = record();
                    let old_gen = session.state.lock().unwrap().child_gen;
                    session.sleep_idle().await;
                    if case == "omitted-config" {
                        let wake = {
                            let session = session.clone();
                            tokio::spawn(async move { session.ensure_awake().await })
                        };
                        wait_for_gate.await;
                        session.handle_session_update(json!({"update": {
                            "sessionUpdate": "config_option_update",
                            "configOptions": [{"id": "tone", "currentValue": "late old generation"}]
                        }}), old_gen);
                        std::fs::write(dir.path().join("release"), "").unwrap();
                        wake.await.unwrap().unwrap();
                    } else {
                        assert!(session.ensure_awake().await.unwrap_err().contains("expected load failure"));
                        session.persist_to_disk().unwrap();
                    }
                    let after = record();
                    assert_eq!(after.latest_config_options, saved.latest_config_options, "{case}");
                    assert_eq!(after.latest_models, saved.latest_models, "{case}");
                }
                "empty-model" | "missing-model" => {
                    session.sleep_idle().await;
                    let err = session.ensure_awake().await.unwrap_err();
                    assert!(err.contains("omitted the current value"), "{case}: {err}");
                    assert_eq!(record().selected_model_id.as_deref(), Some("wanted"));
                }
                "model-update" | "legacy-model" => {
                    session.sleep_idle().await;
                    session.ensure_awake().await.unwrap();
                    let expected = if case == "model-update" { "changed" } else { "wanted" };
                    if case == "model-update" {
                        wait_for_wake_event(&mut rx, case, "latest model", |ev| {
                            ev["type"] == "model_update" && ev["model_id"] == expected
                        }).await;
                    }
                    let (viewer_tx, mut viewer_rx) = mpsc::channel(128);
                    session.subscribe_and_replay(viewer_tx, 0);
                    let snapshot = wait_for_wake_event(&mut viewer_rx, case, "model snapshot", |ev| {
                        ev["type"] == "snapshot_begin"
                    }).await;
                    assert_eq!(snapshot["selected_model_id"], expected);
                    session.persist_to_disk().unwrap();
                    let old_gen = session.state.lock().unwrap().child_gen - 1;
                    session.handle_session_update(json!({"update": {
                        "sessionUpdate": "config_option_update",
                        "configOptions": [{"id": "stale", "category": "model", "currentValue": "old child"}],
                    }}), old_gen);
                    let saved = record();
                    assert_eq!(saved.selected_model_id.as_deref(), Some(expected));
                    assert_eq!(saved.latest_models.unwrap()["currentModelId"], expected);
                    if case == "model-update" {
                        assert_eq!(saved.latest_config_options.unwrap()[0]["currentValue"], expected);
                    }
                }
                _ => unreachable!(),
            }
            let methods = std::fs::read_to_string(dir.path().join("methods")).unwrap();
            assert_eq!(
                methods.lines().filter(|&method| method == "initialize").count(),
                2,
                "{case}: {methods}",
            );
            assert_eq!(
                methods.lines().filter(|&method| method == "session/prompt").count(),
                if case == "legacy-mode" { 2 } else { 0 },
                "{case}: {methods}",
            );
            mgr.shutdown_all().await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn opencode_permission_evidence_survives_model_only_update_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("sessions");
        let script = dir.path().join("native_permission_adapter.py");
        std::fs::write(&script, r#"import json, sys

def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

for line in sys.stdin:
    request = json.loads(line)
    mid = request["id"]
    if request["method"] == "initialize":
        send({"id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif request["method"] == "session/new":
        send({"id": mid, "result": {"sessionId": "sid", "configOptions": [
            {"id": "permissions", "category": "mode", "currentValue": "default"}
        ]}})
        send({"method": "session/update", "params": {"sessionId": "sid", "update": {
            "sessionUpdate": "config_option_update", "configOptions": [
                {"id": "model", "category": "model", "currentValue": "wanted"}
            ]
        }}})
"#).unwrap();
        let mgr = Arc::new(AcpManager::new_with_store_dir(store.clone()));
        let (tx, mut rx) = mpsc::channel(128);
        let session = mgr.create_session_with_descriptor(
            "native-evidence".into(), "Native permission evidence".into(),
            dir.path().to_string_lossy().into_owned(),
            python_agent("opencode", "Native permission evidence", &script),
            String::new(), HashMap::new(), Some(tx),
        ).await.unwrap();
        wait_for_wake_event(&mut rx, "native evidence", "ready", |event| event["state"] == "idle").await;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let saved = session.state.lock().unwrap();
                if saved.selected_model_id.as_deref() == Some("wanted") {
                    break;
                }
                drop(saved);
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        mgr.shutdown_all().await;
        let path = persisted_session_path(&store, &session.id);
        let record = std::fs::read(&path).unwrap();
        let mut saved: PersistedAcpSession = serde_json::from_slice(&record).unwrap();
        assert!(saved.native_modes_seen);
        assert!(!has_permission_config("opencode", saved.latest_config_options.as_ref()));

        for version in [1, 2] {
            saved.v = version;
            std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
            let restored = AcpManager::new_with_store_dir(store.clone());
            let session = restored.get_session("native-evidence").unwrap();
            let st = session.state.lock().unwrap();
            assert_eq!(
                st.native_permission_resolves("opencode", AcpPermissionMode::Ask),
                version == 1,
                "legacy records could count an OpenCode work selector as native permission evidence",
            );
        }
    }

#[test]
fn pi_version_diagnostics_exclude_paths_and_other_stderr() {
    let error = pi_version_error("[openma-pi-acp] error: openma-pi-acp found Pi 0.84.2 at /private/name, which is outside the supported range >=1.3.0 <2.");
    assert_eq!(error.as_deref(), Some("Pi 0.84.2 is incompatible with openma-pi-acp (requires >=1.3.0 <2)"));
    assert!(pi_version_error("openma-pi-acp found Pi secret at /path, which is outside the supported range >=1.3.0 <2.").is_none());
    assert!(pi_version_error("openma-pi-acp found Pi 0.84.2 at /path, which is outside the supported range >=1.3.0 <2. secret").is_none());
}

#[tokio::test]
async fn pi_exit_reports_version_instead_of_stdout_closed() {
    let event = pi_failed_start("openma-pi-acp found Pi 0.84.2 at /private/name, which is outside the supported range >=1.3.0 <2.").await;
    assert_eq!(event["dependency_issue"], "pi_version");
    assert_eq!(event["message"], "Pi 0.84.2 is incompatible with openma-pi-acp (requires >=1.3.0 <2)");
}

#[tokio::test]
async fn pi_exit_reports_rejected_peer_without_leaking_paths() {
    let event = pi_failed_start("openma-pi-acp could not find a @earendil-works/pi-coding-agent installation.\nLooked at:\n /private/name — installed automatically as this package's peer dependency, not chosen by you").await;
    assert_eq!(event["dependency_issue"], "pi_sdk_missing");
    let message = event["message"].as_str().unwrap();
    assert!(message.contains("automatic peer dependency"));
    assert!(!message.contains("/private"));
}

async fn pi_failed_start(stderr: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("pi.py");
    std::fs::write(&script, format!(r#"import sys
sys.stdin.readline()
print("[openma-pi-acp] error: " + {stderr:?}, file=sys.stderr)
sys.exit(1)
"#)).unwrap();
    let mgr = Arc::new(AcpManager::new_with_store_dir(dir.path().join("sessions")));
    let (tx, mut rx) = mpsc::channel(64);
    let _session = mgr.create_session_with_descriptor(
        "pi-test".into(), "Pi".into(), dir.path().to_string_lossy().into_owned(),
        python_agent("pi", "Pi", &script), String::new(), HashMap::new(), Some(tx),
    ).await.unwrap();
    wait_for_wake_event(&mut rx, "pi", "Pi startup", |e| e["type"] == "turn_error").await
}

#[test]
fn pi_sdk_errors_are_actionable_without_exposing_paths() {
    let missing = pi_startup_issue("[openma-pi-acp] error: openma-pi-acp could not find a @earendil-works/pi-coding-agent installation.").unwrap();
    assert_eq!(missing.code, "pi_sdk_missing");
    assert!(missing.message.contains("PI_ACP_PI_PACKAGE_DIR"));
    let invalid = pi_startup_issue("[openma-pi-acp] error: openma-pi-acp could not find a @earendil-works/pi-coding-agent installation at /private/name.").unwrap();
    assert_eq!(invalid.code, "pi_sdk_path");
    assert!(!invalid.message.contains("/private"));
    assert!(pi_startup_issue("some other failure").is_none());
}

#[tokio::test]
async fn codex_provider_switch_forks_on_model_provider_mismatch_and_recreates_when_unprompted() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("codex_fake.py");
    std::fs::write(&script, r#"
import json, sys, uuid, os
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req:
        continue
    method = req["method"]
    params = req.get("params", {})
    reply = {"jsonrpc": "2.0", "id": req["id"], "result": {}}
    if method == "initialize":
        reply["result"] = {
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": True, "sessionCapabilities": {"fork": {}}},
        }
    elif method == "session/new":
        reply["result"] = {"sessionId": f"codex-{uuid.uuid4().hex[:8]}"}
    elif method == "session/prompt":
        with open("transcript", "w") as f:
            f.write(params["sessionId"])
        reply["result"] = {"stopReason": "end_turn"}
    elif method == "session/load":
        # Simulate real codex-acp refusing thread/resume across model_provider.
        del reply["result"]
        reply["error"] = {
            "code": -32600,
            "message": 'Invalid request: This chat uses model provider "omt_proxy" and cannot continue on "openai".',
            "data": {"reason": "model_provider_mismatch"},
        }
    elif method == "session/fork":
        reply["result"] = {"sessionId": f"forked-from-{params['sessionId']}"}
    print(json.dumps(reply), flush=True)
"#).unwrap();

    let mgr = Arc::new(AcpManager::new(None));
    let desc = python_agent("codex", "Codex", &script);
    let (sess, _tx, _rx) = spawn_test_acp_ready(&mgr, "codex-prov", dir.path().to_str().unwrap(), desc).await;
    wait_test_acp_idle(&sess).await;

    // 1. Unprompted Codex session recreates cleanly via session/new on provider switch.
    let before = sess.state.lock().unwrap().acp_session_id.clone().unwrap();
    sess.state.lock().unwrap().provider_id = Some("third-party".into());
    assert!(sess.try_preclaim_provider_switch());
    sess.switch_provider(None).await;
    let after_unprompted = sess.state.lock().unwrap().acp_session_id.clone().unwrap();
    assert_ne!(after_unprompted, before);
    assert!(!after_unprompted.starts_with("forked-from-"));
    assert!(sess.state.lock().unwrap().provider_id.is_none());

    // 2. Prompted Codex session switches across providers via session/fork (never failing with model_provider_mismatch)
    //    and preserves prior history in the same logical session.
    sess.submit_prompt("hello codex".into(), vec![], None, None).await;
    wait_test_acp_idle(&sess).await;
    sess.state.lock().unwrap().provider_id = Some("third-party".into());
    assert!(sess.try_preclaim_provider_switch());
    sess.switch_provider(None).await;
    {
        let st = sess.state.lock().unwrap();
        assert!(!st.sleeping, "session should stay awake after cross-provider fork");
        assert!(st.provider_id.is_none());
        assert_eq!(st.acp_session_id.as_deref(), Some(format!("forked-from-{after_unprompted}").as_str()));
        assert!(st.history.iter().any(|(ev, _)| ev.event["type"] == "user_message" && ev.event["text"] == "hello codex"));
        assert!(st.history.iter().any(|(ev, _)| ev.event["type"] == "system_notice" && ev.event["text"].as_str().unwrap_or("").contains("forked")));
    }

    // 3. Opening a historical Codex session via session/load that hits model_provider_mismatch auto-forks and replays.
    let cur_gen = sess.state.lock().unwrap().child_gen;
    let res = sess
        .open_external_session_rpc(ExternalSessionOpenSpec {
            target_sid: "old-openai-sid".into(),
            cwd: dir.path().to_str().unwrap(),
            do_fork: false,
            supports_load: true,
            supports_fork: true,
            expected_gen: cur_gen,
            timeout: Duration::from_secs(5),
            buffered_replay: true,
            claude_meta: None,
            emit_startup_steps: false,
            skip_post_fork_replay: false,
        })
        .await
        .expect("cross-provider load should auto-fork on Codex");
    assert_eq!(res.0, "forked-from-old-openai-sid");

    sess.kill().await;
}

#[tokio::test]
#[ignore = "requires globally installed Pi and OpenMA"]
async fn real_pi_global_sdk_initialize() {
    use tokio::io::AsyncWriteExt;
    let descriptor = resolve_agent("pi").unwrap();
    let cwd = std::env::current_dir().unwrap();
    let mut cmd = agent_command(&descriptor, &HashMap::new(), &cwd, false).unwrap();
    assert!(cmd.as_std().get_envs().any(|(k, v)| k == "PI_ACP_PI_PACKAGE_DIR" && v.is_some()));
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1,\"clientCapabilities\":{}}}\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let line = lines.next_line().await.unwrap().unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == 1 {
                assert_eq!(reply["result"]["protocolVersion"], 1);
                break;
            }
        }
    }).await.unwrap();
    drop(input);
    child.kill().await.unwrap();
}
