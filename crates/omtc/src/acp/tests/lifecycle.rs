use super::*;

#[test]
fn opencode_waits_for_mcp_fallback_unless_timeout_is_explicit() {
    assert_eq!(session_open_timeout("opencode", INIT_TIMEOUT, None), Duration::from_secs(120));
    assert_eq!(session_open_timeout("opencode", INIT_TIMEOUT, Some(INIT_TIMEOUT)), INIT_TIMEOUT);
    assert_eq!(session_open_timeout("codex", INIT_TIMEOUT, None), INIT_TIMEOUT);
}

#[test]
fn fs_confinement_rejects_parent_traversal_and_outside_symlink() {
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "top-secret").unwrap();

    let workspace = tempfile::tempdir().unwrap();
    let cwd_root = std::fs::canonicalize(workspace.path()).unwrap();
    std::fs::write(cwd_root.join("ok.txt"), "hello\nworld\n").unwrap();

    // Legitimate relative read works
    let read_ok = handle_fs_read_confined(&cwd_root, &json!({ "path": "ok.txt", "line": 2, "limit": 1 })).unwrap();
    assert_eq!(read_ok, "world");

    // Parent traversal blocked
    let err = handle_fs_read_confined(&cwd_root, &json!({ "path": "../secret.txt" })).unwrap_err();
    assert!(err.1.contains("outside") || err.1.contains("failed"));

    // Absolute outside path blocked for read & write
    let err_abs = handle_fs_read_confined(&cwd_root, &json!({ "path": secret.to_string_lossy() })).unwrap_err();
    assert!(err_abs.1.contains("outside"));
    let err_wr = handle_fs_write_confined(
        &cwd_root,
        &json!({ "path": outside.path().join("evil.txt").to_string_lossy(), "content": "x" }),
    )
    .unwrap_err();
    assert!(err_wr.1.contains("outside"));

    // Symlink escaping workspace blocked
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, cwd_root.join("escape_link")).unwrap();
        let err_sym = handle_fs_read_confined(&cwd_root, &json!({ "path": "escape_link" })).unwrap_err();
        assert!(err_sym.1.contains("access denied"), "unexpected: {}", err_sym.1);
    }
}

#[test]
fn enforce_wire_event_budget_keeps_oversized_tool_event_under_512k() {
    let huge = "A".repeat(120 * 1024);
    let diffs: Vec<Value> = (0..10)
        .map(|i| json!({ "type": "diff", "path": format!("f{i}.rs"), "old_text": huge, "new_text": huge }))
        .collect();
    let ev = json!({
        "type": "tool_call_update",
        "tool_call_id": "tc-big",
        "content": diffs,
        "raw_input": huge,
        "raw_output": huge,
    });
    let bounded = enforce_wire_event_budget(ev, MAX_WIRE_EVENT_BYTES);
    let size = serde_json::to_vec(&bounded).unwrap().len();
    assert!(size <= MAX_WIRE_EVENT_BYTES, "size {size} exceeded cap");
}

    #[cfg(unix)]
    #[tokio::test]
    async fn inline_login_recovers_without_sharing_or_recording_login_output() {
        use std::os::unix::fs::PermissionsExt;
        for agent in ["codex", "claude", "antigravity", "qoder", "pi", "opencode"] {
            let mut cases = vec!["session/new", "session/prompt"];
            if agent == "pi" {
                cases.extend(["manual-empty", "manual-existing"]);
            }
            if agent == "claude" {
                cases.extend(["external", "manual-existing", "manual-sleeping"]);
            }
            for case in cases {
                let external = case == "external";
                let auth_at = if external { "session/prompt" } else { case };
                let dir = tempfile::tempdir().unwrap();
                let script = dir.path().join("adapter.py");
                let cli = dir.path().join("login");
                std::fs::write(
                    &script,
                    r#"import sys,json,os
for line in sys.stdin:
    req=json.loads(line)
    if "id" not in req: continue
    msg={"jsonrpc":"2.0","id":req["id"]}
    if req["method"]=="initialize":
        msg["result"]={"protocolVersion":1,"agentCapabilities":{"loadSession":True}}
    elif req["method"]==os.environ["TEST_AUTH_AT"] and not os.path.exists("done"):
        msg["error"]={"code":-32000,"message":"Authentication required"}
    elif req["method"]=="session/load" and os.environ["TEST_AUTH_AT"]=="manual-empty":
        msg["error"]={"code":-32602,"message":"unknown session"}
    elif req["method"]=="session/new" and os.environ["TEST_AUTH_AT"] in ("manual-existing", "manual-sleeping") and os.path.exists("done"):
        msg["error"]={"code":-32602,"message":"must preserve the existing session"}
    elif req["method"]=="session/prompt":
        msg["result"]={"stopReason":"end_turn"}
    else:
        msg["result"]={"sessionId":"recovered"}
    print(json.dumps(msg),flush=True)
"#,
                )
                .unwrap();
                std::fs::write(&cli, "#!/bin/sh\nprintf 'https://example.invalid/private-flow'\nif [ \"$1\" = auth ]; then answer=$(head -c 2); else read -r answer; fi\n[ \"$answer\" = ok ] || exit 1\ntouch \"$(dirname \"$0\")/done\"\n").unwrap();
                std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
                let mut desc = python_agent(agent, agent, &script);
                desc.env.insert("TEST_AUTH_AT".into(), auth_at.into());
                desc.env
                    .insert("TEST_LOGIN_CLI".into(), cli.to_string_lossy().into_owned());
                let mgr = Arc::new(AcpManager::new(None));
                let (tx, mut rx) = mpsc::channel(128);
                let (other, mut other_rx) = mpsc::channel(8);
                let sess = mgr
                    .create_session_with_descriptor(
                        "login-test".into(),
                        "test".into(),
                        dir.path().to_string_lossy().into_owned(),
                        desc,
                        String::new(),
                        HashMap::new(),
                        Some(tx.clone()),
                    )
                    .await
                    .unwrap();
                if auth_at == "session/prompt" {
                    recv_lifecycle_through(&sess, &mut rx, "first ready", |ev| {
                        ev["type"] == "session_ready"
                    })
                    .await;
                    mgr.handle_input("login-test", r#"{"op":"prompt","text":"hello"}"#, &tx)
                        .await;
                }
                let manual = auth_at.starts_with("manual-");
                if manual {
                    recv_lifecycle_through(&sess, &mut rx, "idle", |ev| ev["state"] == "idle").await;
                    sess.emit_event(json!({"type":"agent_message_chunk","text":"Welcome","turn_id":""}));
                    if auth_at == "manual-existing" || auth_at == "manual-sleeping" {
                        mgr.handle_input("login-test", r#"{"op":"prompt","text":"first"}"#, &tx).await;
                        recv_lifecycle_through(&sess, &mut rx, "turn", |ev| ev["type"] == "turn_done").await;
                    }
                    if auth_at == "manual-sleeping" {
                        sess.hibernate_for_shutdown().await;
                        let st = sess.state.lock().unwrap();
                        assert!(st.sleeping);
                        assert_eq!(st.agent_state, "sleeping");
                    }
                } else {
                    recv_lifecycle_through(&sess, &mut rx, "login", |ev| ev["inline_login"] == true).await;
                }
                for cancel in [true, false] {
                    if external {
                        std::fs::write(dir.path().join("done"), "").unwrap();
                        mgr.handle_input("login-test", r#"{"op":"agent_login","action":"retry"}"#, &tx).await;
                        break;
                    }
                    if manual && cancel {
                        continue;
                    }
                    let (owner, mut owner_rx) = mpsc::channel(8);
                    mgr.dispatch_input(
                        "login-test".into(),
                        json!({"op":"agent_login","action":"start","reply":"openai",
                            "resume_key":"a".repeat(64)}).to_string(),
                        owner.clone(),
                    );
                    let events = recv_lifecycle_through(&sess, &mut owner_rx, "login output", |ev| {
                        ev["state"] == "output"
                    })
                    .await;
                    assert_eq!(events.last().unwrap()["seq"], 0);
                    mgr.handle_input(
                        "login-test",
                        r#"{"op":"agent_login","action":"reply","reply":"ok"}"#,
                        &other,
                    )
                    .await;
                    let rejected = recv_lifecycle_through(&sess, &mut other_rx, "busy", |ev| {
                        ev["state"] == "busy"
                    })
                    .await;
                    assert!(!format!("{rejected:?}").contains("private-flow"));
                    if !cancel {
                        owner_rx.close();
                        for (key, state) in [("b", "busy"), ("a", "resumed")] {
                            mgr.handle_input("login-test",
                                &json!({"op":"agent_login","action":"resume","resume_key":key.repeat(64)}).to_string(),
                                &other).await;
                            let events = recv_lifecycle_through(&sess, &mut other_rx, state, |ev| ev["state"] == state).await;
                            assert_eq!(format!("{events:?}").contains("private-flow"), state == "resumed");
                        }
                    }
                    if cancel {
                        mgr.handle_input(
                            "login-test",
                            r#"{"op":"agent_login","action":"cancel"}"#,
                            &owner,
                        )
                        .await;
                        recv_lifecycle_through(&sess, &mut owner_rx, "cancel", |ev| {
                            ev["state"] == "cancelled"
                        })
                        .await;
                    }
                }
                if !external {
                    mgr.handle_input(
                        "login-test",
                        r#"{"op":"agent_login","action":"reply","reply":"ok"}"#,
                        &other,
                    )
                    .await;
                }
                recv_lifecycle_through(&sess, &mut rx, "ready", |ev| ev["type"] == "session_ready")
                    .await;
                recv_lifecycle_through(&sess, &mut rx, "idle after login", |ev| {
                    ev["type"] == "agent_status" && ev["state"] == "idle"
                })
                .await;
                if auth_at == "session/new" || manual {
                    mgr.handle_input("login-test", r#"{"op":"prompt","text":"hello"}"#, &tx)
                        .await;
                }
                recv_lifecycle_through(&sess, &mut rx, "first response", |ev| {
                    ev["type"] == "turn_done"
                })
                .await;
                {
                    let st = sess.state.lock().unwrap();
                    assert_eq!(st.acp_session_id.as_deref(), Some("recovered"));
                    assert!(
                        !st.history
                            .iter()
                            .any(|(ev, _)| ev.event.to_string().contains("private-flow"))
                    );
                }
                sess.kill().await;
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_macos_keychain_conflict_guides_and_clears_in_one_click() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude-cfg");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"valid-tok","refreshToken":"valid-ref","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        let stale_marker = dir.path().join("keychain-present");
        let lock_marker = dir.path().join("keychain-locked");
        std::fs::write(&stale_marker, "1").unwrap();
        std::fs::write(&lock_marker, "1").unwrap();

        let security_cli = dir.path().join("mock-security");
        std::fs::write(
            &security_cli,
            format!(
                r#"#!/bin/sh
cmd="$1"
if [ "$cmd" = "find-generic-password" ]; then
    if [ -f "{stale}" ]; then
        printf '"mdat"<timedate>=0x00 "20250101000000Z\\000"\n'
        exit 0
    fi
    exit 44
fi
if [ "$cmd" = "delete-generic-password" ]; then
    if [ -f "{locked}" ]; then
        exit 36
    fi
    if [ -f "{stale}" ]; then
        rm -f "{stale}"
        exit 0
    fi
    exit 44
fi
exit 1
"#,
                stale = stale_marker.display(),
                locked = lock_marker.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&security_cli, std::fs::Permissions::from_mode(0o700)).unwrap();

        let script = dir.path().join("claude_adapter.py");
        std::fs::write(
            &script,
            format!(
                r#"import sys,json,os
for line in sys.stdin:
    req=json.loads(line)
    if "id" not in req: continue
    msg={{"jsonrpc":"2.0","id":req["id"]}}
    if req["method"]=="initialize":
        msg["result"]={{"protocolVersion":1,"agentCapabilities":{{"loadSession":True}}}}
    elif req["method"]=="session/prompt" and os.path.exists("{stale}"):
        msg["error"]={{"code":-32603,"message":"Internal error: Failed to authenticate: OAuth session expired and could not be refreshed"}}
    elif req["method"]=="session/prompt":
        msg["result"]={{"stopReason":"end_turn"}}
    else:
        msg["result"]={{"sessionId":"kc-session"}}
    print(json.dumps(msg),flush=True)
"#,
                stale = stale_marker.display(),
            ),
        )
        .unwrap();

        let mut desc = python_agent("claude", "Claude Code", &script);
        desc.env.insert(
            "TEST_KEYCHAIN_CLI".into(),
            security_cli.to_string_lossy().into_owned(),
        );
        let mut extra_env = HashMap::new();
        extra_env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            claude_dir.to_string_lossy().into_owned(),
        );
        let mgr = Arc::new(AcpManager::new(None));
        let (tx, mut rx) = mpsc::channel(128);
        let sess = mgr
            .create_session_with_descriptor(
                "kc-test".into(),
                "test".into(),
                dir.path().to_string_lossy().into_owned(),
                desc,
                String::new(),
                extra_env,
                Some(tx.clone()),
            )
            .await
            .unwrap();
        recv_lifecycle_through(&sess, &mut rx, "initial ready", |ev| {
            ev["type"] == "session_ready"
        })
        .await;

        mgr.handle_input("kc-test", r#"{"op":"prompt","text":"hello"}"#, &tx)
            .await;
        let events = recv_lifecycle_through(&sess, &mut rx, "keychain conflict", |ev| {
            ev["auth_issue"] == "claude_macos_keychain_conflict"
        })
        .await;
        assert!(events.iter().any(|ev| {
            ev["event"]["auth_issue"] == "claude_macos_keychain_conflict"
                && ev["event"]["inline_login"] == true
        }));

        // First attempt while Keychain is locked must report keychain_locked and keep login flow alive.
        let (viewer, mut viewer_rx) = mpsc::channel(16);
        mgr.handle_input(
            "kc-test",
            r#"{"op":"agent_login","action":"clear_keychain"}"#,
            &viewer,
        )
        .await;
        recv_lifecycle_through(&sess, &mut viewer_rx, "keychain locked", |ev| {
            ev["state"] == "keychain_locked"
        })
        .await;
        assert!(stale_marker.exists());

        // Unlock Keychain and retry one-click clear: deletes stale item, restarts adapter, replays prompt.
        std::fs::remove_file(&lock_marker).unwrap();
        mgr.handle_input(
            "kc-test",
            r#"{"op":"agent_login","action":"clear_keychain"}"#,
            &viewer,
        )
        .await;
        recv_lifecycle_through(&sess, &mut rx, "reopened ready", |ev| {
            ev["type"] == "session_ready"
        })
        .await;
        recv_lifecycle_through(&sess, &mut rx, "replayed turn done", |ev| {
            ev["type"] == "turn_done"
        })
        .await;
        assert!(!stale_marker.exists());
        sess.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_macos_keychain_locked_guides_and_unlocks_inline_without_terminal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude-cfg");
        std::fs::create_dir_all(&claude_dir).unwrap();
        // No .credentials.json — credentials live only in macOS Keychain.
        let lock_marker = dir.path().join("keychain-locked");
        let argv_log = dir.path().join("argv.log");
        let kc_path = dir.path().join("login.keychain-db");
        std::fs::write(&lock_marker, "1").unwrap();

        let security_cli = dir.path().join("mock-security");
        std::fs::write(
            &security_cli,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> "{argv}"
cmd="$1"
if [ "$cmd" = "find-generic-password" ]; then
    printf 'keychain: "{kc}"\n'
    printf '"mdat"<timedate>=0x00 "20261224140725Z\\000"\n'
    exit 0
fi
if [ "$cmd" = "show-keychain-info" ]; then
    if [ -f "{locked}" ]; then
        printf 'security: SecKeychainCopySettings %s: User interaction is not allowed.\n' "$2" >&2
        exit 36
    fi
    exit 0
fi
if [ "$cmd" = "unlock-keychain-stdin" ]; then
    pw="$(cat)"
    if [ "$pw" = "my-secret-pass!" ]; then
        rm -f "{locked}"
        exit 0
    fi
    exit 51
fi
exit 1
"#,
                argv = argv_log.display(),
                kc = kc_path.display(),
                locked = lock_marker.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&security_cli, std::fs::Permissions::from_mode(0o700)).unwrap();

        let script = dir.path().join("claude_locked_adapter.py");
        std::fs::write(
            &script,
            format!(
                r#"import sys,json,os
for line in sys.stdin:
    req=json.loads(line)
    if "id" not in req: continue
    msg={{"jsonrpc":"2.0","id":req["id"]}}
    if req["method"]=="initialize":
        msg["result"]={{"protocolVersion":1,"agentCapabilities":{{"loadSession":True}}}}
    elif req["method"]=="session/prompt" and os.path.exists("{locked}"):
        msg["error"]={{"code":-32603,"message":"Internal error: Not logged in · Please run /login"}}
    elif req["method"]=="session/prompt":
        msg["result"]={{"stopReason":"end_turn"}}
    else:
        msg["result"]={{"sessionId":"kc-locked-session"}}
    print(json.dumps(msg),flush=True)
"#,
                locked = lock_marker.display(),
            ),
        )
        .unwrap();

        let mut desc = python_agent("claude", "Claude Code", &script);
        desc.env.insert(
            "TEST_KEYCHAIN_CLI".into(),
            security_cli.to_string_lossy().into_owned(),
        );
        let mut extra_env = HashMap::new();
        extra_env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            claude_dir.to_string_lossy().into_owned(),
        );
        let mgr = Arc::new(AcpManager::new(None));
        let (tx, mut rx) = mpsc::channel(128);
        let sess = mgr
            .create_session_with_descriptor(
                "kc-locked-test".into(),
                "test".into(),
                dir.path().to_string_lossy().into_owned(),
                desc,
                String::new(),
                extra_env,
                Some(tx.clone()),
            )
            .await
            .unwrap();
        recv_lifecycle_through(&sess, &mut rx, "initial ready", |ev| {
            ev["type"] == "session_ready"
        })
        .await;

        mgr.handle_input("kc-locked-test", r#"{"op":"prompt","text":"continue"}"#, &tx)
            .await;
        let events = recv_lifecycle_through(&sess, &mut rx, "keychain locked issue", |ev| {
            ev["auth_issue"] == "claude_macos_keychain_locked"
        })
        .await;
        assert!(events.iter().any(|ev| {
            ev["event"]["auth_issue"] == "claude_macos_keychain_locked"
                && ev["event"]["inline_login"] == true
        }));
        assert_eq!(sess.state.lock().unwrap().agent_state, "error");

        // Wrong password reports keychain_wrong_password, returns to error (not stuck in starting),
        // and keeps login flow open.
        let (viewer, mut viewer_rx) = mpsc::channel(16);
        mgr.handle_input(
            "kc-locked-test",
            r#"{"op":"agent_login","action":"unlock_keychain","reply":"wrong-pass"}"#,
            &viewer,
        )
        .await;
        recv_lifecycle_through(&sess, &mut viewer_rx, "wrong password", |ev| {
            ev["state"] == "keychain_wrong_password"
        })
        .await;
        assert!(lock_marker.exists());
        assert_eq!(sess.state.lock().unwrap().agent_state, "error");

        // Correct password unlocks Keychain via stdin (never argv), restarts adapter, and finishes the turn.
        mgr.handle_input(
            "kc-locked-test",
            r#"{"op":"agent_login","action":"unlock_keychain","reply":"my-secret-pass!"}"#,
            &viewer,
        )
        .await;
        recv_lifecycle_through(&sess, &mut rx, "reopened ready", |ev| {
            ev["type"] == "session_ready"
        })
        .await;
        recv_lifecycle_through(&sess, &mut rx, "replayed turn done", |ev| {
            ev["type"] == "turn_done"
        })
        .await;
        assert!(!lock_marker.exists());
        let logged_argv = std::fs::read_to_string(&argv_log).unwrap_or_default();
        assert!(!logged_argv.contains("my-secret-pass!"), "password must never appear in argv");
        assert!(!logged_argv.contains("wrong-pass"), "password must never appear in argv");
        sess.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_full_lifecycle_streaming_tools_diff_permission_and_replay() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("workspace_agent.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "LocalACP", "version": "1.2.3"},
                "agentCapabilities": {}
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "sessionId": "acp-sess-42",
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [
                        {"id": "default", "name": "Default"},
                        {"id": "plan", "name": "Plan"}
                    ]
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [
                        {"name": "review", "description": "Review code"}
                    ]
                }
            }
        })
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "Inspect file", "priority": "high", "status": "in_progress"},
                        {"content": "Apply fix", "priority": "high", "status": "pending"}
                    ]
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "Checking files..."}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Edit app.rs",
                    "kind": "edit",
                    "status": "in_progress",
                    "locations": [{"path": "app.rs", "line": 1}]
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": {
                "sessionId": "acp-sess-42",
                "toolCall": {
                    "toolCallId": "tc-1",
                    "title": "Edit app.rs",
                    "kind": "edit",
                    "content": [
                        {"type": "diff", "path": "app.rs", "oldText": "let x = 1;\n", "newText": "let x = 2;\n"}
                    ]
                },
                "options": [
                    {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}
                ]
            }
        })
        perm_reply = json.loads(sys.stdin.readline())
        outcome = perm_reply["result"]["outcome"]
        send({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "fs/write_text_file",
            "params": {"sessionId": "acp-sess-42", "path": "app.rs", "content": "let x = 2;\n"}
        })
        _ = json.loads(sys.stdin.readline())
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-1",
                    "status": "completed",
                    "content": [
                        {"type": "diff", "path": "app.rs", "oldText": "let x = 1;\n", "newText": "let x = 2;\n"}
                    ]
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"Done ({outcome['outcome']}:{outcome.get('optionId')})"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"stopReason": "end_turn"}
        })
"#,
        )
        .unwrap();

        let mgr = Arc::new(AcpManager::new(None));
        let (tx, mut rx) = mpsc::channel(256);
        let desc = python_agent("local-acp", "LocalACP", &script);
        let sess = mgr
            .create_session_with_descriptor(
                "acp-s1".into(),
                "本地进程".into(),
                dir.path().to_string_lossy().into_owned(),
                desc,
                String::new(),
                HashMap::new(),
                Some(tx.clone()),
            )
            .await
            .unwrap();

        let ready = recv_lifecycle_through(&sess, &mut rx, "session_ready", |ev| ev["type"] == "session_ready").await;
        assert_eq!(ready.last().unwrap()["event"]["agent_version"], "1.2.3");
        assert!(
            mgr.handle_input("acp-s1", r#"{"op":"prompt","text":"Fix x"}"#, &tx)
                .await
        );
        let opening = recv_lifecycle_through(&sess, &mut rx, "permission_request", |ev| ev["type"] == "permission_request").await;
        let permission = &opening.last().unwrap()["event"];
        let perm_id = permission["request_id"].as_str().unwrap();
        recv_lifecycle_through(&sess, &mut rx, "awaiting_permission", |ev| {
            ev["type"] == "agent_status" && ev["state"] == "awaiting_permission"
        }).await;

        // 重复创建附着到同一会话。尾页只有状态，仍须带上待审批的选项和改动原文。
        let (paged, mut page_rx) = mpsc::channel(4);
        let args = AcpCreateArgs::parse(
            ACP_CREATE_CMD,
            r#"{"agent_id":"local-acp","history_page_size":1}"#,
        )
        .unwrap();
        let (_, spawned) = mgr
            .create_session(
                "acp-s1".into(),
                String::new(),
                String::new(),
                args,
                HashMap::new(),
                Some(paged.clone()),
                0,
                0,
            )
            .await
            .unwrap();
        assert!(!spawned);
        let tail = recv_lifecycle_through(&sess, &mut page_rx, "snapshot_end", |ev| ev["type"] == "snapshot_end").await;
        let begin = &tail[0]["event"];
        assert_eq!(begin["history_paged"], true);
        assert_eq!(begin["capabilities"]["attachments"], true);
        assert_eq!(begin["capabilities"]["queue"], true);
        assert_eq!(begin["first_seq"], begin["latest_seq"]);
        let restored: Vec<_> = tail
            .iter()
            .filter(|ev| ev["event"]["type"] == "permission_request")
            .collect();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0]["seq"], 0);
        assert_eq!(restored[0]["event"], *permission);
        let page = json!({
            "op":"history_page", "history_epoch":begin["history_epoch"],
            "before_seq":begin["first_seq"], "limit":96, "request_id":"previous",
        })
        .to_string();
        assert!(mgr.handle_input("acp-s1", &page, &paged).await);
        let previous = recv_lifecycle_through(&sess, &mut page_rx, "history_page", |ev| {
            ev["type"] == "history_page"
        }).await.pop().unwrap();
        assert_eq!(previous["seq"], 0);
        assert_eq!(
            previous["event"]["events"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["event"],
            *permission
        );

        // Invalid option_id MUST NOT consume or cancel the pending permission!
        let bad = json!({
            "op": "permission",
            "request_id": perm_id,
            "option_id": "bogus_option",
            "cancelled": false,
        })
        .to_string();
        assert!(mgr.handle_input("acp-s1", &bad, &tx).await);

        // Now valid approval still succeeds!
        let approve = json!({
            "op": "permission",
            "request_id": perm_id,
            "option_id": "allow_once",
            "cancelled": false,
        })
        .to_string();
        assert!(mgr.handle_input("acp-s1", &approve, &tx).await);

        let live = recv_lifecycle_through(&sess, &mut rx, "turn_done", |ev| ev["type"] == "turn_done").await;
        let resumed = recv_lifecycle_through(&sess, &mut page_rx, "turn_done", |ev| ev["type"] == "turn_done").await;
        assert_eq!(live, resumed);
        let mut seq = begin["latest_seq"].as_u64().unwrap();
        let mut text = String::new();
        let mut diff = None;
        for envelope in &live {
            seq += 1;
            assert_eq!(envelope["seq"], seq);
            let event = &envelope["event"];
            match event["type"].as_str() {
                Some("agent_message_chunk") => text.push_str(event["text"].as_str().unwrap()),
                Some("tool_call_update") => diff = event["content"][0]["new_text"].as_str(),
                _ => {}
            }
        }
        assert_eq!(text, "Done (selected:allow_once)");
        assert_eq!(diff, Some("let x = 2;\n"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("app.rs")).unwrap(),
            "let x = 2;\n"
        );

        let (tx2, mut rx2) = mpsc::channel(256);
        assert!(mgr.subscribe_and_replay("acp-s1", tx2, 0));
        let replay = recv_lifecycle_through(&sess, &mut rx2, "snapshot_end", |ev| ev["type"] == "snapshot_end").await;
        assert_eq!(replay[0]["event"]["type"], "snapshot_begin");
        assert!(
            replay
                .iter()
                .any(|ev| ev["event"]["type"] == "session_ready")
        );
        assert!(replay.iter().any(|ev| ev["event"]["type"] == "turn_done"));

        // Purge kills AND removes from manager so replay can no longer see it
        assert!(mgr.purge_session("acp-s1").await);
        assert!(!mgr.has_session("acp-s1"));
    }

    #[tokio::test]
    async fn acp_yolo_timing_and_idle_sleep_session_load_resume() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock_acp_resume.py");
        std::fs::write(
            &script,
            r#"import json, os, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

loaded_sid = None
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "MockResumeACP", "version": "2.0.0"},
                "agentCapabilities": {"loadSession": True}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-resume-99"}})
    elif method == "session/load":
        loaded_sid = msg["params"]["sessionId"]
        if os.path.exists("fail-load"):
            send({"jsonrpc": "2.0", "method": "session/update",
                  "params": {"sessionId": loaded_sid, "update": {
                      "sessionUpdate": "available_commands_update",
                      "availableCommands": [{"name": "$wrong-child"}],
                  }}})
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -1, "message": "load failed"}})
            continue
        for update in [
            {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "old replay"}},
            {"sessionUpdate": "available_commands_update", "availableCommands": [
                {"name": "review-branch", "input": {"hint": "branch name"}},
                {"name": "$project-skill", "description": "Project skill"},
            ]},
        ]:
            send({"jsonrpc": "2.0", "method": "session/update",
                  "params": {"sessionId": loaded_sid, "update": update}})
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        text = msg["params"]["prompt"][0]["text"]
        if text not in ("hi", "wake up"):
            send({"jsonrpc": "2.0", "method": "session/update",
                  "params": {"sessionId": sid, "update": {
                      "sessionUpdate": "agent_message_chunk",
                      "content": {"type": "text", "text": text},
                  }}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
            continue
        send({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "session/request_permission",
            "params": {
                "sessionId": sid,
                "toolCall": {"toolCallId": "tc-y", "title": "Run tool", "kind": "execute"},
                "options": [
                    {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}
                ]
            }
        })
        perm_reply = json.loads(sys.stdin.readline())
        opt = perm_reply["result"]["outcome"].get("optionId")
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"pid={os.getpid()} sid={sid} loaded={loaded_sid} opt={opt}"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        )
        .unwrap();

        let mgr = Arc::new(AcpManager::new(None));
        let (tx, mut rx) = mpsc::channel(256);
        let desc = python_agent("mock-resume", "MockResumeACP", &script);
        let (session, _) = mgr
            .create_session_with_descriptor_checked(
                "acp-yolo-1".into(),
                "YOLO Resume".into(),
                dir.path().to_string_lossy().into_owned(),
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

        #[cfg(windows)]
        {
            assert!(session.path_within_workspace(r"src\新 文件.rs"));
            assert!(session.path_within_workspace(dir.path().join("new.rs").to_str().unwrap()));
            assert!(!session.path_within_workspace(r"C:other.rs"));
            assert!(!session.path_within_workspace(r"\outside.rs"));
            assert!(!session.path_within_workspace(r"src\..\outside.rs"));
        }
        assert!(session.is_auto_edit_safe(
            "edit",
            &json!({ "locations": [{ "path": "src/main.rs" }] }),
        ));
        assert!(!session.is_auto_edit_safe(
            "edit",
            &json!({ "locations": [{ "path": "../outside.rs" }] }),
        ));
        assert!(!session.is_auto_edit_safe(
            "execute",
            &json!({ "locations": [{ "path": "src/main.rs" }] }),
        ));
        assert!(!session.is_auto_edit_safe("edit", &json!({})));
        assert!(!session.is_auto_edit_safe("read", &json!({})));
        assert!(!session.is_auto_edit_safe("search", &json!({})));
        assert!(!session.is_auto_edit_safe(
            "edit",
            &json!({
                "locations": [{ "path": "src/main.rs" }],
                "rawInput": { "file_path": "/etc/passwd" }
            }),
        ));
        assert!(!session.is_auto_edit_safe(
            "edit",
            &json!({
                "locations": [{ "path": "src/main.rs" }],
                "rawInput": { "edits": [{ "path": "../outside.rs" }] }
            }),
        ));
        assert!(!session.is_auto_edit_safe(
            "edit",
            &json!({
                "locations": [{ "path": "src/main.rs" }],
                "rawInput": { "unknown_arg": "/etc/passwd" }
            }),
        ));
        assert!(session.is_auto_edit_safe(
            "edit",
            &json!({
                "locations": [{ "path": "src/main.rs" }],
                "rawInput": { "file_path": "src/lib.rs", "old_string": "a", "new_string": "b" }
            }),
        ));
        #[cfg(unix)]
        {
            let link_path = dir.path().join("dangling_out");
            let _ = std::os::unix::fs::symlink("/tmp/omt-nonexistent-escape-target", &link_path);
            assert!(!session.is_auto_edit_safe(
                "edit",
                &json!({ "locations": [{ "path": "dangling_out" }] }),
            ));
        }

        // Wait until session is ready & idle
        for _ in 0..30 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let ev = decode_event(&msg);
            if ev["event"]["type"] == "agent_status" && ev["event"]["state"] == "idle" {
                break;
            }
        }
        let pid1 = session.catalog_snapshot().pid;
        assert!(pid1 > 0);

        // Turn 1: YOLO auto-approves permission and emits created_at_ms + duration_ms
        assert!(mgr.handle_input("acp-yolo-1", r#"{"op":"prompt","text":"hi"}"#, &tx).await);
        let mut saw_auto_approved = false;
        let mut saw_created_at = false;
        let mut saw_duration = false;
        let mut turn1_text = String::new();
        for _ in 0..40 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let ev = decode_event(&msg);
            match ev["event"]["type"].as_str() {
                Some("user_message") => {
                    saw_created_at = ev["event"]["created_at_ms"].as_u64().unwrap_or(0) > 0;
                }
                Some("permission_resolved") => {
                    saw_auto_approved = ev["event"]["auto_approved"].as_bool() == Some(true);
                }
                Some("agent_message_chunk") => {
                    turn1_text.push_str(ev["event"]["text"].as_str().unwrap_or(""));
                }
                Some("turn_done") => {
                    saw_duration = ev["event"]["completed_at_ms"].as_u64().unwrap_or(0) > 0
                        && ev["event"]["duration_ms"].is_u64();
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_created_at);
        assert!(saw_auto_approved);
        assert!(saw_duration);
        assert!(turn1_text.contains("sid=acp-resume-99 loaded=None opt=allow_once"), "got {turn1_text}");

        // Put idle session to sleep: process is reclaimed (pid=0), session stays running & sleeping
        session.sleep_idle().await;
        let snap = session.catalog_snapshot();
        assert!(snap.running);
        assert_eq!(snap.pid, 0);
        assert_eq!(snap.agent_state, "sleeping");

        let marker = dir.path().join("fail-load");
        std::fs::write(&marker, "").unwrap();
        let failure = session.ensure_awake().await.unwrap_err();
        assert!(failure.contains("load failed"));
        assert_eq!(session.catalog_snapshot().agent_state, "sleeping");
        std::fs::remove_file(marker).unwrap();

        // Turn 2: automatically respawns a new CLI process and resumes via session/load with acp-resume-99!
        assert!(mgr.handle_input("acp-yolo-1", r#"{"op":"prompt","text":"wake up"}"#, &tx).await);
        let mut turn2_text = String::new();
        let mut commands = None;
        let mut saw_done2 = false;
        for _ in 0..40 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let ev = decode_event(&msg);
            match ev["event"]["type"].as_str() {
                Some("available_commands") => {
                    assert!(commands.is_none(), "恢复失败的进程不应发布命令列表");
                    commands = Some(ev["event"]["commands"].clone());
                }
                Some("agent_message_chunk") => {
                    turn2_text.push_str(ev["event"]["text"].as_str().unwrap_or(""));
                }
                Some("turn_done") => {
                    saw_done2 = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_done2);
        assert!(!turn2_text.contains("old replay"));
        let commands = commands.expect("恢复会话时应更新命令和技能列表");
        assert_eq!(commands[0]["name"], "review-branch");
        assert_eq!(commands[0]["input_hint"], "branch name");
        assert_eq!(commands[1]["name"], "$project-skill");
        assert_eq!(commands[1]["description"], "Project skill");
        let pid2 = session.catalog_snapshot().pid;
        assert!(pid2 > 0 && pid2 != pid1, "expected fresh child pid != {pid1}, got {pid2}");
        assert!(
            turn2_text.contains("sid=acp-resume-99 loaded=acp-resume-99 opt=allow_once"),
            "expected session/load resume, got {turn2_text}"
        );

        for text in ["/review-branch main", "请用 $project-skill 检查改动"] {
            let command = json!({"op": "prompt", "text": text}).to_string();
            assert!(mgr.handle_input("acp-yolo-1", &command, &tx).await);
            let reply = tokio::time::timeout(Duration::from_secs(5), async {
                let mut reply = String::new();
                while let Some(message) = rx.recv().await {
                    let event = decode_event(&message);
                    match event["event"]["type"].as_str() {
                        Some("agent_message_chunk") => {
                            reply.push_str(event["event"]["text"].as_str().unwrap());
                        }
                        Some("turn_done") => return reply,
                        Some("turn_error") => panic!("发送命令失败 {event}"),
                        _ => {}
                    }
                }
                panic!("命令回复前会话已关闭");
            })
            .await
            .unwrap();
            assert_eq!(reply, text);
        }
        assert!(mgr.purge_session("acp-yolo-1").await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_persists_across_manager_restart_and_auto_wakes_with_usage() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("acp-store");
        let work_dir = dir.path().join("ws");
        std::fs::create_dir_all(&work_dir).unwrap();
        let script = dir.path().join("mock_persist_acp.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import sys, json
loaded_sid = None
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "protocolVersion":1,
            "agentCapabilities":{"loadSession":True,"promptCapabilities":{"image":True}},
            "agentInfo":{"name":"MockPersist","version":"2.0.0"}
        }}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "sessionId":"persist-sid-77",
            "models":{"currentModelId":"mock-pro","availableModels":[{"modelId":"mock-pro","name":"Mock Pro"}]}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"persist-sid-77",
            "update":{"sessionUpdate":"usage_update","used":4096,"size":1048576}
        }}), flush=True)
    elif method == "session/load":
        loaded_sid = msg["params"]["sessionId"]
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{
            "models":{"currentModelId":"mock-pro","availableModels":[{"modelId":"mock-pro","name":"Mock Pro"}]}
        }}), flush=True)
    elif method == "session/prompt":
        txt = msg["params"]["prompt"][0].get("text", "")
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":loaded_sid or "persist-sid-77",
            "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":f"loaded={loaded_sid} echo={txt}"}}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#,
        )
        .unwrap();
        let desc = python_agent("mock-persist", "MockPersist", &script);

        let mgr1 = Arc::new(AcpManager::new_with_store_dir(store_dir.clone()));
        let (tx1, mut rx1) = mpsc::channel(256);
        let _s1 = mgr1
            .create_session_with_descriptor(
                "acp-persist-1".into(),
                "Persist".into(),
                work_dir.to_string_lossy().into_owned(),
                desc.clone(),
                String::new(),
                HashMap::new(),
                Some(tx1.clone()),
            )
            .await
            .unwrap();
        for _ in 0..30 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx1.recv())
                .await
                .unwrap()
                .unwrap();
            let ev = decode_event(&msg);
            if ev["event"]["type"] == "usage_update" {
                assert_eq!(ev["event"]["used"].as_u64(), Some(4096));
                assert_eq!(ev["event"]["size"].as_u64(), Some(1048576));
                break;
            }
        }
        // Simulate omtc transport restart/upgrade: hibernate & persist instead of losing session!
        mgr1.shutdown_all().await;
        assert!(store_dir.join("acp-persist-1.json").exists());

        // Start a brand-new AcpManager pointing at the same store dir
        let mgr2 = Arc::new(AcpManager::new_with_store_dir(store_dir.clone()));
        assert!(mgr2.has_session("acp-persist-1"));
        assert!(mgr2.is_running("acp-persist-1"));
        let snap = mgr2.get_session("acp-persist-1").unwrap().catalog_snapshot();
        assert_eq!(snap.agent_state, "sleeping");
        assert_eq!(snap.acp_session_id.as_deref(), Some("persist-sid-77"));

        // Inject mock descriptor onto restored session so wake + session/load + prompt
        // are exercised end-to-end against the new AcpManager instance.
        *mgr2
            .get_session("acp-persist-1")
            .unwrap()
            .test_descriptor
            .lock()
            .unwrap() = Some(desc.clone());
        let (tx2, mut rx2) = mpsc::channel(256);
        assert!(mgr2.subscribe_and_replay("acp-persist-1", tx2.clone(), 0));
        let mut saw_usage_replay = false;
        let mut saw_acp_sid = false;
        for _ in 0..20 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx2.recv())
                .await
                .unwrap()
                .unwrap();
            let ev = decode_event(&msg);
            if ev["event"]["type"] == "snapshot_begin" {
                saw_acp_sid = ev["event"]["acp_session_id"].as_str() == Some("persist-sid-77");
            }
            if ev["event"]["type"] == "usage_update" {
                saw_usage_replay = ev["event"]["used"].as_u64() == Some(4096);
            }
            if ev["event"]["type"] == "snapshot_end" {
                break;
            }
        }
        assert!(saw_acp_sid);
        assert!(saw_usage_replay);

        // Send a real prompt after restart and verify session/load resumed `persist-sid-77`!
        let prompt_cmd = json!({ "op": "prompt", "text": "after restart" }).to_string();
        mgr2.handle_input("acp-persist-1", &prompt_cmd, &tx2).await;
        let mut resumed_reply = String::new();
        for _ in 0..40 {
            let msg = tokio::time::timeout(Duration::from_secs(5), rx2.recv())
                .await
                .unwrap()
                .unwrap();
            let ev = decode_event(&msg);
            if ev["event"]["type"] == "agent_message_chunk" {
                resumed_reply.push_str(ev["event"]["text"].as_str().unwrap_or(""));
            }
            if ev["event"]["type"] == "turn_done" {
                break;
            }
        }
        assert!(
            resumed_reply.contains("loaded=persist-sid-77")
                && resumed_reply.contains("echo=after restart"),
            "expected session/load resume reply, got: {resumed_reply:?}"
        );

        assert!(mgr2.purge_session("acp-persist-1").await);
        assert!(!store_dir.join("acp-persist-1.json").exists());
    }

    #[test]
    fn initialize_params_keeps_agent_native_fs_and_image_read_tools() {
        let claude = AcpSession::initialize_params_for_agent("claude");
        assert_eq!(claude["clientCapabilities"]["fs"]["readTextFile"], json!(false));
        assert_eq!(claude["clientCapabilities"]["fs"]["writeTextFile"], json!(false));
        assert_eq!(claude["clientCapabilities"]["terminal"], json!(false));
        assert!(claude["clientCapabilities"]["session"]["cursors"].is_object());
        assert_eq!(
            claude["clientCapabilities"]["session"]["configOptions"]["boolean"],
            json!(true)
        );
        let air_caps = claude["clientCapabilities"]["_meta"]["jetbrains"]["air"]["capabilities"]
            .as_array()
            .expect("claude should advertise AIR capabilities");
        for cap in ["sessionFailure", "sessionRewind", "nativeSubagentSessions", "asyncTasks"] {
            assert!(air_caps.contains(&json!(cap)), "missing AIR capability {cap}");
        }

        let codex = AcpSession::initialize_params_for_agent("codex");
        assert_eq!(codex["clientCapabilities"]["fs"]["readTextFile"], json!(false));
        assert_eq!(codex["clientCapabilities"]["fs"]["writeTextFile"], json!(false));
        assert!(codex["clientCapabilities"]["session"]["cursors"].is_object());
        assert_eq!(
            codex["clientCapabilities"]["session"]["configOptions"]["boolean"],
            json!(true)
        );
        let codex_air = codex["clientCapabilities"]["_meta"]["jetbrains"]["air"]["capabilities"]
            .as_array()
            .expect("codex should advertise AIR capabilities");
        for cap in ["sessionFailure", "sessionRewind", "nativeSubagentSessions", "asyncTasks"] {
            assert!(codex_air.contains(&json!(cap)), "codex missing AIR capability {cap}");
        }
    }

    #[test]
    fn legacy_claude_persisted_session_auto_migrates_once_and_set_config_aliases_interoperate() {
        let legacy_opts = json!([
            {
                "id": "thought_level",
                "name": "Thinking level",
                "category": "thought_level",
                "type": "select",
                "currentValue": "high",
                "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]
            }
        ]);
        let mut rec = PersistedAcpSession {
            v: 2,
            id: "acp-legacy-1".into(),
            name: "Claude".into(),
            agent_id: "claude".into(),
            agent_name: "Claude Code".into(),
            cwd: "/tmp".into(),
            provider_id: None,
            extra_env: HashMap::new(),
            permission_mode: "ask".into(),
            mode_sync_pending: false,
            mode_downgrade_blocked: false,
            pending_downgrade_mode: None,
            previous_conversation: None,
            fork_parent: None,
            unprompted_local: false,
            acp_session_id: Some("claude-sid-1".into()),
            supports_load_session: true,
            supports_list_sessions: true,
            supports_fork_session: true,
            active_goal: None,
            goal_rev: 0,
            keep_alive: false,
            auto_retry_limit: None,
            omt_name_pinned: false,
            explicitly_killed: false,
            ready_event: Some(json!({
                "type": "session_ready",
                "config_options": legacy_opts,
            })),
            latest_mode: None,
            native_modes_seen: false,
            latest_config_options: Some(legacy_opts),
            latest_commands: None,
            latest_plan: None,
            latest_usage: None,
            latest_models: None,
            selected_model_id: None,
            pending_model_id: None,
            history_epoch: "ep-1".into(),
            prompt_capabilities: None,
            queued_prompts: Vec::new(),
            unknown_prompts: Vec::new(),
            dispatching_prompt: None,
            next_seq: 1,
            next_turn_id: 1,
            next_perm_id: 1,
            next_queue_id: 1,
            history: Vec::new(),
        };

        // First migration converts `thought_level` -> `effort` once; second call is a no-op.
        assert!(migrate_legacy_persisted_session(&mut rec));
        assert_eq!(rec.latest_config_options.as_ref().unwrap()[0]["id"], json!("effort"));
        assert_eq!(rec.latest_config_options.as_ref().unwrap()[0]["category"], json!("thought_level"));
        assert_eq!(rec.latest_config_options.as_ref().unwrap()[0]["currentValue"], json!("high"));
        assert_eq!(
            rec.ready_event.as_ref().unwrap()["config_options"][0]["id"],
            json!("effort")
        );
        assert!(!migrate_legacy_persisted_session(&mut rec));

        // SetConfig alias & boolean/select coercion works in both directions.
        let new_live = json!([
            { "id": "effort", "category": "thought_level", "type": "select", "currentValue": "medium" },
            { "id": "fast", "category": "speed", "type": "boolean", "currentValue": false },
            { "id": "ultracode", "category": "model_config", "type": "boolean", "currentValue": false }
        ]);
        assert_eq!(
            resolve_config_option_write(Some(&new_live), "thought_level", &json!("high")),
            ("effort".into(), json!("high"))
        );
        assert_eq!(
            resolve_config_option_write(Some(&new_live), "fast-mode", &json!("on")),
            ("fast".into(), json!(true))
        );
        let old_live = json!([
            { "id": "thought_level", "category": "thought_level", "type": "select", "currentValue": "high" },
            { "id": "fast-mode", "category": "speed", "type": "select", "currentValue": "off", "options": [{"value":"off"},{"value":"fast"}] }
        ]);
        assert_eq!(
            resolve_config_option_write(Some(&old_live), "effort", &json!("max")),
            ("thought_level".into(), json!("max"))
        );
        assert_eq!(
            resolve_config_option_write(Some(&old_live), "fast", &json!(true)),
            ("fast-mode".into(), json!("fast"))
        );

        // Legacy adapter detection for discovery & initialize handshake.
        let legacy_desc = crate::acp_registry::AcpAgentDescriptor {
            id: "claude".into(),
            name: "Claude Code".into(),
            command: "/usr/local/bin/claude-code-acp".into(),
            args: Vec::new(),
            env: HashMap::new(),
            available: true,
            source: "native".into(),
            install_hint: String::new(),
        };
        assert!(legacy_desc.is_legacy_adapter());
        assert!(legacy_desc.to_public().adapter_upgrade_recommended);
        assert!(legacy_desc.to_public().adapter_upgrade_hint.contains("@agentclientprotocol/claude-agent-acp"));

        let new_desc = crate::acp_registry::AcpAgentDescriptor {
            command: "/usr/local/bin/claude-agent-acp".into(),
            ..legacy_desc.clone()
        };
        assert!(!new_desc.is_legacy_adapter());
        assert!(!new_desc.to_public().adapter_upgrade_recommended);

        assert!(detect_legacy_claude_adapter("claude", "@zed-industries/claude-code-acp", "0.16.2", false).is_some());
        assert!(detect_legacy_claude_adapter("claude", "@agentclientprotocol/claude-agent-acp", "0.120.1", true).is_none());
        assert!(detect_legacy_claude_adapter("codex", "@agentclientprotocol/codex-acp", "1.4.0", false).is_some());
        assert!(detect_legacy_claude_adapter("codex", "@agentclientprotocol/codex-acp", "2.15.0", true).is_some());
        assert!(detect_legacy_claude_adapter("codex", "@agentclientprotocol/codex-acp", "2.16.1", true).is_some());
        assert!(detect_legacy_claude_adapter("codex", "@zed-industries/codex-acp", "0.9.5", false).is_some());
        assert!(detect_legacy_claude_adapter("codex", "@agentclientprotocol/codex-acp", "2.18.0", true).is_none());
        assert!(detect_legacy_claude_adapter("pi", "pi-acp", "0.0.36", false).is_some());
        assert!(detect_legacy_claude_adapter("pi", "@openma/pi-acp", "0.1.7", false).is_some());
        assert!(detect_legacy_claude_adapter("pi", "@openma/pi-acp", "0.1.9", false).is_none());
    }
