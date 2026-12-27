use super::*;

#[cfg(unix)]
    #[tokio::test]
    async fn incomplete_prompt_cannot_cross_a_late_settings_change_or_pollute_the_next_frame() {
        for conflict in ["permission", "model"] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("sessions");
            let script = dir.path().join("partial_adapter.py");
            std::fs::write(dir.path().join("case"), conflict).unwrap();
            std::fs::write(&script, r#"import json, signal, sys, time
from pathlib import Path

root = Path(__file__).parent
case = (root / "case").read_text()
signal.signal(signal.SIGTERM, lambda *_: None)
source = sys.stdin.buffer

def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

def gate(name):
    while not (root / name).exists():
        time.sleep(0.002)

while line := source.readline():
    rpc = json.loads(line)
    method = rpc["method"]
    mid = rpc["id"]
    if method == "initialize":
        send({"id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method in ("session/new", "session/load"):
        meta = {"sessionId": "sid", "models": {"currentModelId": "wanted"},
                "modes": {"currentModeId": "default", "availableModes": [{"id": "default"}]}}
        send({"id": mid, "result": meta})
        testing_this_process = method == "session/new" if case == "permission" else method == "session/load"
        if testing_this_process and not (root / "prefix-read").exists():
            prefix = source.read(4096)
            assert len(prefix) == 4096 and b'\n' not in prefix
            (root / "prefix-read").touch()
            gate("announce-conflict")
            update = {"sessionUpdate": "current_mode_update", "currentModeId": "bypassPermissions"} if case == "permission" else {
                "sessionUpdate": "current_model_update", "currentModelId": "different"}
            send({"method": "session/update", "params": {"sessionId": "sid", "update": update}})
            gate("read-rest")
            whole = prefix + source.readline()
            try:
                parsed = json.loads(whole)
            except (UnicodeDecodeError, json.JSONDecodeError):
                (root / "discarded").write_text(str(len(whole)))
            else:
                (root / "unexpected-frame").write_text(parsed.get("method", "unknown"))
            break
    elif method == "session/prompt":
        with (root / "received").open("a") as out:
            out.write(rpc["params"]["prompt"][0]["text"][:20] + "\n")
        send({"id": mid, "result": {"stopReason": "end_turn"}})
"#).unwrap();
            let mgr = Arc::new(AcpManager::new_with_store_dir(store.clone()));
            let (tx, mut rx) = mpsc::channel(128);
            let session = mgr.create_session_with_descriptor(
                format!("partial-{conflict}"), "Partial ACP frame".into(),
                dir.path().to_string_lossy().into_owned(),
                python_agent("claude-partial-test", "Partial ACP frame", &script),
                String::new(), HashMap::new(), Some(tx.clone()),
            ).await.unwrap();
            wait_for_wake_event(&mut rx, conflict, "initial ready", |event| event["state"] == "idle").await;
            if conflict == "model" {
                session.sleep_idle().await;
                session.wake_for_viewer().await;
                wait_for_wake_event(&mut rx, conflict, "wake ready", |event| event["type"] == "session_ready" && event["models"]["currentModelId"] == "wanted").await;
            }
            let a = json!({"op": "prompt", "text": format!("first prompt {}", "x".repeat(1024 * 1024)),
                "client_req_id": "origin-a", "attachments": [{"kind": "image", "name": "keep.png",
                "mime_type": "image/png", "data_b64": "YWJj"}]});
            assert!(mgr.handle_input(&session.id, &a.to_string(), &tx).await);
            tokio::time::timeout(Duration::from_secs(3), async {
                while !dir.path().join("prefix-read").exists() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }).await.expect("child did not receive a real incomplete prefix");

            let b = json!({"op": "prompt", "text": "second prompt"});
            assert!(mgr.handle_input(&session.id, &b.to_string(), &tx).await);
            std::fs::write(dir.path().join("announce-conflict"), "").unwrap();
            wait_for_wake_event(&mut rx, conflict, "conflict read by omtc", |event| {
                event["mode_id"] == "bypassPermissions" || event["model_id"] == "different"
            }).await;
            std::fs::write(dir.path().join("read-rest"), "").unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while !dir.path().join("discarded").exists() && !dir.path().join("unexpected-frame").exists() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }).await.expect("child did not receive EOF on interrupted frame");
            assert!(!dir.path().join("unexpected-frame").exists());
            wait_for_wake_event(&mut rx, conflict, "child retired", |event| event["state"] == "sleeping").await;
            let save_path = persisted_session_path(&store, &session.id);
            let saved: PersistedAcpSession = serde_json::from_slice(&std::fs::read(save_path).unwrap()).unwrap();
            assert!(saved.dispatching_prompt.is_none());
            assert_eq!(saved.queued_prompts.len(), 2);
            assert_eq!(saved.queued_prompts[0].client_req_id.as_deref(), Some("origin-a"));
            assert_eq!(saved.queued_prompts[0].attachments[0].data_b64.as_deref(), Some("YWJj"));
            assert_eq!(saved.queued_prompts[1].text, "second prompt");
            assert!(!saved.history.iter().any(|event| event.event["type"] == "user_message"));

            session.wake_for_viewer().await;
            for _ in 0..2 {
                wait_for_wake_event(&mut rx, conflict, "queued prompt completed", |event| event["type"] == "turn_done").await;
            }
            assert_eq!(std::fs::read_to_string(dir.path().join("received")).unwrap(), "first prompt xxxxxxx\nsecond prompt\n");
            mgr.shutdown_all().await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn queued_prompt_persists_at_stdin_admission() {
        use std::os::fd::AsRawFd;

        for case in ["blocked", "power-loss", "disk-failure", "claude-plan", "cancel-active", "cancel-row", "preempt", "late-mode-ack",
            "model-notice-first", "model-ack-first", "model-ack-alone"] {
            let dir = tempfile::tempdir().unwrap();
            let store = dir.path().join("sessions");
            let script = dir.path().join("queue_adapter.py");
            std::fs::write(dir.path().join("case"), case).unwrap();
            std::fs::write(&script, r#"import json, sys, time
from pathlib import Path
root = Path(__file__).parent
case = (root / "case").read_text()

def send(*messages):
    sys.stdout.write("".join(json.dumps({"jsonrpc": "2.0", **msg}) + "\n" for msg in messages))
    sys.stdout.flush()

def mode_notice(mode):
    return {"method": "session/update", "params": {"sessionId": "sid", "update": {
        "sessionUpdate": "current_mode_update", "currentModeId": mode,
    }}}

def gate(name):
    while not (root / name).exists():
        time.sleep(0.005)

for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    mid = request["id"]
    if method == "initialize":
        send({"id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method in ("session/new", "session/load"):
        resumed = method == "session/load"
        modes = ["default", "plan", "dontAsk", "bypassPermissions"]
        options = [{"id": "mode", "category": "mode", "type": "select", "currentValue": "default",
                    "options": [{"value": mode, "name": mode} for mode in modes]}]
        opening = {"id": mid, "result": {"sessionId": "sid", "configOptions": options}}
        if case == "claude-plan":
            options.append({"id": "model", "category": "model", "currentValue": "old"})
            update = {"method": "session/update", "params": {"sessionId": "sid", "update": {
                "sessionUpdate": "current_model_update", "currentModelId": "new",
            }}}
            send(opening, mode_notice("plan"), update)
        else:
            send(opening)
        if case == "blocked":
            gate("announce-conflict")
            send(mode_notice("bypassPermissions"))
        if not resumed and case in ("blocked", "power-loss", "cancel-active", "cancel-row", "preempt"):
            gate("read-stdin")
    elif method == "session/set_mode":
        target = request["params"]["modeId"]
        if case == "late-mode-ack" and target == "bypassPermissions":
            send(mode_notice("plan"), {"id": mid, "result": {}})
        else:
            send({"id": mid, "result": {}}, mode_notice(target))
    elif method == "session/set_model":
        reply = {"id": mid, "result": {}}
        notice = {"method": "session/update", "params": {"sessionId": "sid", "update": {
            "sessionUpdate": "current_model_update", "currentModelId": "different",
        }}}
        if case == "model-notice-first":
            send(notice, reply)
        elif case == "model-ack-first":
            send(reply, notice)
        else:
            send(reply)
    elif method == "session/prompt":
        with (root / ("received-after-restart" if resumed else "received")).open("a") as f:
            f.write(request["params"]["prompt"][0]["text"][:20] + "\n")
        chunk = {"method": "session/update", "params": {"sessionId": "sid", "update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "immediate"},
        }}}
        send(chunk, {"id": mid, "result": {"stopReason": "end_turn"}})
"#).unwrap();

            let mgr = Arc::new(AcpManager::new_with_store_dir(store.clone()));
            let (tx, mut rx) = mpsc::channel(128);
            let session = mgr.create_session_with_descriptor(
                "queue-admission".into(), "Queue admission".into(),
                dir.path().to_string_lossy().into_owned(),
                python_agent("claude-queue-test", "Queue admission adapter", &script),
                String::new(), HashMap::new(), Some(tx.clone()),
            ).await.unwrap();
            let ready = wait_for_wake_event(&mut rx, case, "session_ready", |ev| ev["type"] == "session_ready").await;
            wait_for_wake_event(&mut rx, case, "ready", |ev| ev["state"] == "idle").await;
            let save_path = persisted_session_path(&store, &session.id);
            let record = || -> PersistedAcpSession {
                serde_json::from_slice(&std::fs::read(&save_path).unwrap()).unwrap()
            };
            let set_mode = |mode: &str| {
                let cmd = json!({"op": "set_mode", "mode_id": mode}).to_string();
                let tx = &tx;
                let mgr = &mgr;
                let sid = &session.id;
                async move { assert!(mgr.handle_input(sid, &cmd, tx).await) }
            };
            if case == "claude-plan" {
                assert_eq!(ready["current_mode"], "plan");
                assert_eq!(ready["config_options"][0]["currentValue"], "plan");
                assert_eq!(ready["config_options"][1]["currentValue"], "new");
                for mode in ["dontAsk", "default", "plan"] {
                    set_mode(mode).await;
                    wait_for_wake_event(&mut rx, case, mode, |ev| {
                        ev["type"] == "config_update" && ev["config_options"][0]["currentValue"] == mode
                    }).await;
                    let cmd = json!({"op": "prompt", "text": mode}).to_string();
                    assert!(mgr.handle_input(&session.id, &cmd, &tx).await);
                    wait_for_wake_event(&mut rx, case, "mode prompt complete", |ev| {
                        ev["type"] == "turn_done"
                    }).await;
                }
                assert_eq!(std::fs::read_to_string(dir.path().join("received")).unwrap(), "dontAsk\ndefault\nplan\n");
                mgr.shutdown_all().await;
                continue;
            }

            if case == "late-mode-ack" {
                set_mode("bypassPermissions").await;
                wait_for_wake_event(&mut rx, case, "newer explicit mode", |ev| {
                    ev["type"] == "config_update" && ev["config_options"][0]["currentValue"] == "plan"
                }).await;
                let cmd = json!({"op": "prompt", "text": "allowed in Plan"}).to_string();
                assert!(mgr.handle_input(&session.id, &cmd, &tx).await);
                wait_for_wake_event(&mut rx, case, "prompt stays authorized", |ev| {
                    ev["type"] == "turn_done"
                }).await;
                assert_eq!(record().latest_mode.as_deref(), Some("plan"));
                mgr.shutdown_all().await;
                continue;
            }

            if case.starts_with("model-") {
                let cmd = json!({"op": "set_model", "model_id": "requested"}).to_string();
                assert!(mgr.handle_input(&session.id, &cmd, &tx).await);
                let expected = if case == "model-ack-alone" { "requested" } else { "different" };
                wait_for_wake_event(&mut rx, case, "accepted model", |ev| {
                    ev["type"] == "model_update" && ev["model_id"] == expected
                }).await;
                assert_eq!(record().selected_model_id.as_deref(), Some(expected));
                mgr.shutdown_all().await;
                continue;
            }

            let writer = session.stdin.lock().await;
            if matches!(case, "blocked" | "cancel-active" | "cancel-row" | "preempt") {
                // Fill the real nonblocking child pipe; the adapter is waiting
                // to report its new mode before it starts reading any input.
                let fd = writer.as_ref().unwrap().as_raw_fd();
                let spaces = [b' '; 4096];
                loop {
                    let written = unsafe { libc::write(fd, spaces.as_ptr().cast(), spaces.len()) };
                    if written < 0 {
                        assert_eq!(std::io::Error::last_os_error().kind(), std::io::ErrorKind::WouldBlock);
                        break;
                    }
                    assert!(written > 0);
                }
            }

            let prompt = QueuedPrompt {
                delivery_unknown: false,
                continuation: false,
                auto_retry_attempt: 0,
                goal_rev: None,
                queue_id: "q-admission".into(),
                text: if case == "power-loss" {
                    format!("uncertain prompt {}", "x".repeat(2 * 1024 * 1024))
                } else {
                    "retained prompt".into()
                },
                attachments: if case == "power-loss" {
                    vec![AcpPromptAttachment {
                        kind: "image".into(), path: None, name: "sample.png".into(),
                        mime_type: Some("image/png".into()),
                        data_b64: Some("cHJpdmF0ZS10ZXN0LWJ5dGVz".into()),
                    }]
                } else {
                    Vec::new()
                },
                created_at_ms: now_ms(), provider_id: None,
                provider_bound: true, client_req_id: Some("req-admission".into()),
                merged_client_req_ids: Vec::new(),
            };
            session.commit_queue_mutation(false, |_, queue| {
                queue.push_back(prompt.clone());
                Ok(Some(()))
            }).unwrap();
            session.drain_next_queued_prompt();
            let backup = dir.path().join("backup");
            if case == "disk-failure" {
                std::fs::rename(&store, &backup).unwrap();
                std::fs::write(&store, "file conflicts with session store").unwrap();
            }
            drop(writer);
            wait_for_wake_event(&mut rx, case, "prompt claimed", |ev| ev["state"] == "thinking").await;
            if case == "blocked" {
                assert_eq!(session.state.lock().unwrap().next_waiting_prompt().unwrap().queue_id, prompt.queue_id);
                std::fs::write(dir.path().join("announce-conflict"), "").unwrap();
                wait_for_wake_event(&mut rx, case, "conflicting mode", |ev| {
                    ev["type"] == "config_update" && ev["config_options"][0]["currentValue"] == "bypassPermissions"
                }).await;
                std::fs::write(dir.path().join("read-stdin"), "").unwrap();
            }
            if matches!(case, "cancel-active" | "cancel-row" | "preempt") {
                let b = json!({"op": "prompt", "text": "B after cancel"});
                assert!(mgr.handle_input(&session.id, &b.to_string(), &tx).await);
                tokio::time::timeout(Duration::from_secs(2), async {
                    while record().dispatching_prompt.is_none() {
                        tokio::task::yield_now().await;
                    }
                }).await.expect("A was never armed");
                let cmd = match case {
                    "cancel-active" => json!({"op": "cancel"}),
                    "cancel-row" => json!({"op": "cancel_queued", "queue_id": prompt.queue_id}),
                    _ => {
                        let record = record();
                        let next = record.queued_prompts.iter().find(|item| item.text == "B after cancel").unwrap();
                        json!({"op": "send_queued_now", "queue_id": next.queue_id})
                    }
                };
                assert!(mgr.handle_input(&session.id, &cmd.to_string(), &tx).await);
                wait_for_wake_event(&mut rx, case, "A cancelled before write", |ev| {
                    ev["type"] == "turn_done" && ev["stop_reason"] == "cancelled"
                }).await;
                let cancelled = record();
                assert_eq!(cancelled.queued_prompts.iter().any(|entry| entry.queue_id == prompt.queue_id), case == "preempt");
                assert!(cancelled.dispatching_prompt.is_none_or(|entry| entry.prompt.queue_id != prompt.queue_id));
                std::fs::write(dir.path().join("read-stdin"), "").unwrap();
                wait_for_wake_event(&mut rx, case, "B completed", |ev| {
                    ev["type"] == "turn_done" && ev["stop_reason"] == "end_turn"
                }).await;
                let expected = if case == "preempt" {
                    wait_for_wake_event(&mut rx, case, "A completed after B", |ev| {
                        ev["type"] == "turn_done" && ev["stop_reason"] == "end_turn"
                    }).await;
                    "B after cancel\nretained prompt\n"
                } else {
                    "B after cancel\n"
                };
                assert_eq!(std::fs::read_to_string(dir.path().join("received")).unwrap(), expected);
                mgr.shutdown_all().await;
                continue;
            }
            if case == "power-loss" {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while record().dispatching_prompt.is_none() {
                        tokio::task::yield_now().await;
                    }
                }).await.expect("delivery journal did not reach disk before the stalled write");
                let on_disk = record();
                assert!(on_disk.queued_prompts.is_empty());
                assert!(!on_disk.history.iter().any(|ev| ev.event["type"] == "user_message"));
                let recovered_store = dir.path().join("restored");
                std::fs::create_dir(&recovered_store).unwrap();
                std::fs::copy(&save_path, persisted_session_path(&recovered_store, &session.id)).unwrap();
                for attempt in 0..2 {
                    let reloaded = AcpManager::new_with_store_dir(recovered_store.clone());
                    let restored = reloaded.get_session(&session.id).unwrap();
                    {
                        let state = restored.state.lock().unwrap();
                        assert!(state.next_waiting_prompt().is_none());
                        let unknown = &state.queued_prompts[0];
                        assert!(unknown.delivery_unknown);
                        assert_eq!(unknown.text, prompt.text);
                        assert_eq!(unknown.client_req_id, prompt.client_req_id);
                        assert_eq!(unknown.attachments[0].data_b64, prompt.attachments[0].data_b64);
                        let queue_event = state.queue_update();
                        assert_eq!(queue_event["items"][0]["delivery_unknown"], true);
                        assert!(!queue_event.to_string().contains("cHJpdmF0ZS10ZXN0LWJ5dGVz"));
                        assert!(state.history.iter().any(|(ev, _)| {
                            ev.event["type"] == "turn_error"
                                && ev.event["message"].as_str().unwrap_or_default().contains("uncertain prompt")
                        }));
                    }
                    restored.persist_to_disk().unwrap();
                    let old = json!({"op": "send_queued_now", "queue_id": prompt.queue_id});
                    assert!(reloaded.handle_input(&restored.id, &old.to_string(), &tx).await);
                    assert!(restored.state.lock().unwrap().next_waiting_prompt().is_none());
                    if attempt == 1 {
                        *restored.test_descriptor.lock().unwrap() = Some(python_agent("claude-queue-test", "Queue admission adapter", &script));
                        let sync = json!({"op": "sync", "after_seq": 0});
                        assert!(reloaded.handle_input(&restored.id, &sync.to_string(), &tx).await);
                        wait_for_wake_event(&mut rx, case, "restored child ready", |ev| ev["type"] == "session_ready").await;
                        let resend = json!({"op": "resend_queued", "queue_id": prompt.queue_id});
                        for _ in 0..2 {
                            assert!(reloaded.handle_input(&restored.id, &resend.to_string(), &tx).await);
                        }
                        wait_for_wake_event(&mut rx, case, "resent prompt completed", |ev| ev["type"] == "turn_done").await;
                        assert_eq!(std::fs::read_to_string(dir.path().join("received-after-restart")).unwrap().lines().count(), 1);
                        reloaded.shutdown_all().await;
                    }
                }
                std::fs::write(dir.path().join("read-stdin"), "").unwrap();
            } else {
                wait_for_wake_event(&mut rx, case, "pre-admission error", |ev| ev["type"] == "turn_error").await;
                if case == "disk-failure" {
                    std::fs::remove_file(&store).unwrap();
                    std::fs::rename(&backup, &store).unwrap();
                }
                let on_disk = record();
                assert_eq!(on_disk.queued_prompts[0].queue_id, prompt.queue_id);
                assert!(on_disk.dispatching_prompt.is_none());
                assert!(!on_disk.history.iter().any(|ev| ev.event["type"] == "user_message"));
                assert!(!dir.path().join("received").exists());
                if case == "blocked" {
                    set_mode("default").await;
                } else {
                    let cmd = json!({"op": "send_queued_now", "queue_id": prompt.queue_id}).to_string();
                    assert!(mgr.handle_input(&session.id, &cmd, &tx).await);
                }
            }
            wait_for_wake_event(&mut rx, case, "queued prompt complete", |ev| ev["type"] == "turn_done").await;
            assert_eq!(std::fs::read_to_string(dir.path().join("received")).unwrap().lines().count(), 1);
            let state = session.state.lock().unwrap();
            let user = state.history.iter().find(|(ev, _)| ev.event["type"] == "user_message").unwrap().0.seq;
            let response = state.history.iter().find(|(ev, _)| ev.event["type"] == "agent_message_chunk").unwrap().0.seq;
            assert!(user < response, "{case}");
            drop(state);
            mgr.shutdown_all().await;
        }
    }

#[test]
fn codex_prompt_failure_uses_terminal_metadata_only() {
    let mut reply = json!({ "stopReason": "end_turn" });
    assert_eq!(codex_prompt_failure(&reply), None);
    reply["_meta"] = json!({ "jetbrains": { "air": {
        "version": 1, "sessionFailure": { "severity": "warning", "title": "Retrying" },
    } } });
    assert_eq!(codex_prompt_failure(&reply), None);
    reply["_meta"]["jetbrains"]["air"]["sessionFailure"] = json!({
        "severity": "error", "title": "Stream ended before completion",
    });
    assert_eq!(
        codex_prompt_failure(&reply).as_deref(),
        Some("Stream ended before completion")
    );
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires configured ACP agents and an LLM provider"]
async fn e2e_multi_agent_provider_smoke() {
    let provider_id = std::env::var("OMT_E2E_PROVIDER").unwrap_or_else(|_| "llama".into());
    let agents =
        std::env::var("OMT_E2E_AGENTS").unwrap_or_else(|_| "claude,codex,pi,opencode".into());
    let agents: Vec<_> = agents
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect();
    assert!(
        !agents.is_empty(),
        "OMT_E2E_AGENTS must name at least one agent"
    );
    let prompt = std::env::var("OMT_E2E_PROMPT")
        .unwrap_or_else(|_| "Reply with exactly OK and nothing else.".into());
    let expected = std::env::var("OMT_E2E_EXPECTED").unwrap_or_else(|_| "OK".into());
    assert!(
        !expected.trim().is_empty(),
        "OMT_E2E_EXPECTED must be nonempty"
    );
    let workdir;
    let cwd = match std::env::var("OMT_E2E_CWD") {
        Ok(cwd) => cwd,
        Err(_) => {
            workdir = tempfile::tempdir().unwrap();
            workdir.path().to_string_lossy().into_owned()
        }
    };
    let error_category = |message: &str| {
        if let Some(category) = classify_stderr_line(message) {
            return category;
        }
        if message.contains(" is not installed") || message.starts_with("unknown ACP agent") {
            "agent_unavailable"
        } else if message.starts_with("LLM provider ") {
            "provider_configuration"
        } else if message
            .to_ascii_lowercase()
            .contains("stream ended before completion")
        {
            "incomplete_upstream_stream"
        } else if message.contains("timed out") {
            "timeout"
        } else if message.contains("stdout closed")
            || message.starts_with("ACP agent disconnected")
        {
            "agent_disconnected"
        } else if message.starts_with("Agent selected model ") {
            "unexpected_model"
        } else if message.starts_with("failed to launch ACP agent ") {
            "spawn_failed"
        } else if message.starts_with("ACP '") {
            "agent_rpc_error"
        } else {
            "unclassified"
        }
    };
    let exercise_new_session = matches!(
        std::env::var("OMT_E2E_NEW_SESSION").as_deref(),
        Ok("1")
    );
    let mgr = Arc::new(AcpManager::new(None));
    let mut failures = Vec::new();
    for agent_id in agents {
        let (mut tx, mut rx) = mpsc::channel(512);
        let sid = format!("e2e-{agent_id}-{}", now_ms());
        let exercise_pi_resume = agent_id == "pi";
        let codex_guarded_mode = agent_id == "codex"
            && matches!(
                std::env::var("OMT_ACCEPTANCE_CODEX_CLI").as_deref(),
                Ok("guarded" | "guarded-error")
            );
        let mut extra_env = HashMap::new();
        if exercise_pi_resume && let Ok(dir) = std::env::var("OMT_E2E_PI_SESSION_DIR") {
            extra_env.insert("PI_ACP_SESSION_DIR".into(), dir);
        }
        let args = AcpCreateArgs {
            v: 1,
            agent_id: agent_id.to_string(),
            initial_prompt: prompt.clone(),
            history_page_size: 0,
            yolo: false,
            permission_mode: Some(
                if exercise_pi_resume || codex_guarded_mode {
                    "yolo"
                } else {
                    "ask"
                }
                .into(),
            ),
            provider_id: (!provider_id.is_empty()).then(|| provider_id.clone()),
            model_id: None,
            resume_session_id: None,
            fork_session: false,
            user_set_name: false,
        };
        let session = match mgr
            .create_session(
                sid.clone(),
                format!("e2e-{agent_id}"),
                cwd.clone(),
                args,
                extra_env,
                Some(tx.clone()),
                0,
                0,
            )
            .await
        {
            Ok((session, _)) => session,
            Err(error) => {
                failures.push(format!(
                    "{agent_id}: stage=create category={}",
                    error_category(&error)
                ));
                continue;
            }
        };
        // Comma-separated targets. An empty entry switches back to the device default.
        let switch_targets = std::env::var("OMT_E2E_SWITCH_PROVIDER").ok();
        let mut switch_to = switch_targets.as_deref().into_iter().flat_map(|s| s.split(','));
        let mut new_session_done = false;
        let mut phase = "spawn";
        let mut reply = String::new();
        let response_timeout = if exercise_new_session {
            Duration::from_secs(180)
        } else {
            Duration::from_secs(90)
        };
        let result = tokio::time::timeout(response_timeout, async {
            let mut pi_restarted = false;
            while let Some(msg) = rx.recv().await {
                let event = decode_event(&msg);
                let event = &event["event"];
                match event["type"].as_str() {
                    Some("startup_step") => {
                        phase = match event["phase"].as_str() {
                            Some("spawning") => "spawn",
                            Some("initializing") => "initialize",
                            Some("opening_session") => "session_new",
                            _ => phase,
                        };
                    }
                    Some("session_ready") => phase = "prompt",
                    Some("agent_message_chunk") => {
                        reply.push_str(event["text"].as_str().unwrap_or_default());
                    }
                    Some("turn_done") => {
                        let expected_stop_reason = event["stop_reason"] == "end_turn";
                        // openma-pi-acp may prepend its version and model banner to the first reply.
                        let expected_reply = reply.trim() == expected.trim()
                            || (exercise_pi_resume && reply.starts_with("**pi v")
                                && reply.trim_end().strip_suffix(expected.trim())
                                    .is_some_and(|prefix| prefix.ends_with('\n')));
                        if expected_stop_reason && expected_reply {
                            if exercise_new_session && !new_session_done {
                                let (old_id, epoch, provider, cwd) = {
                                    let st = session.state.lock().unwrap();
                                    (st.acp_session_id.clone(), st.history_epoch.clone(),
                                     st.provider_id.clone(), st.cwd.clone())
                                };
                                mgr.handle_input(&sid, r#"{"op":"new_session"}"#, &tx).await;
                                {
                                    let st = session.state.lock().unwrap();
                                    if st.agent_state != "idle" || st.acp_session_id == old_id
                                        || st.acp_session_id.as_deref().is_none_or(str::is_empty)
                                        || st.history_epoch == epoch || st.provider_id != provider
                                        || st.cwd != cwd || session.id != sid
                                    {
                                        return Err("new_session failed to replace conversation in place".into());
                                    }
                                }
                                let (tx2, mut rx2) = mpsc::channel(512);
                                if !mgr.subscribe_and_replay(&sid, tx2.clone(), 0) {
                                    return Err("resubscribe after new_session rejected".into());
                                }
                                loop {
                                    let msg = rx2.recv().await.ok_or("resync channel closed")?;
                                    match decode_event(&msg)["event"]["type"].as_str() {
                                        Some("user_message") => return Err("resync leaked old message".into()),
                                        Some("snapshot_end") => break,
                                        _ => {}
                                    }
                                }
                                if std::env::var("OMT_E2E_RETURN_PREVIOUS").as_deref() == Ok("1") {
                                    let previous = session.state.lock().unwrap().previous_conversation.clone()
                                        .ok_or("missing previous conversation")?;
                                    let load = json!({"op":"load_session", "session_id":previous.session_id,
                                        "cwd":previous.cwd});
                                    mgr.handle_input(&sid, &load.to_string(), &tx2).await;
                                    {
                                        let st = session.state.lock().unwrap();
                                        if st.acp_session_id != old_id || st.previous_conversation.is_some() {
                                            let message = st.history.iter().rev()
                                                .find(|(ev, _)| ev.event["type"] == "turn_error")
                                                .and_then(|(ev, _)| ev.event["message"].as_str()).unwrap_or("");
                                            let cause = if message.contains("Session not found") { "missing" }
                                                else if message.contains("verification") { "settings" }
                                                else if message.contains("historical session") { "load" }
                                                else { error_category(message) };
                                            return Err(format!("failed to resume previous conversation: {cause}"));
                                        }
                                    }
                                    // Drain the replay before checking the next live reply.
                                    if !mgr.subscribe_and_replay(&sid, tx2.clone(), 0) {
                                        return Err("resubscribe after resume rejected".into());
                                    }
                                    while recv_event(&mut rx2).await["event"]["type"] != "snapshot_end" {}
                                }
                                let cmd = json!({"op":"prompt","text": prompt}).to_string();
                                if !mgr.handle_input(&sid, &cmd, &tx2).await {
                                    return Err("prompt after new_session rejected".into());
                                }
                                reply.clear();
                                new_session_done = true;
                                tx = tx2;
                                rx = rx2;
                                continue;
                            }
                            if let Some(pid) = switch_to.next() {
                                let before = session.state.lock().unwrap().acp_session_id.clone();
                                let target = (!pid.is_empty()).then(|| pid.to_owned());
                                let expected_model = target.as_deref()
                                    .map(|id| crate::llm_proxy::resolve_provider_for_agent(id, agent_id))
                                    .transpose()?
                                    .and_then(|p| crate::llm_proxy::effective_default_model_for_agent(&p, agent_id));
                                if !session.try_preclaim_provider_switch() {
                                    return Err("provider switch rejected".into());
                                }
                                session.switch_provider(target.clone()).await;
                                {
                                    let st = session.state.lock().unwrap();
                                    if st.sleeping || st.provider_id != target
                                        || st.acp_session_id != before
                                        || expected_model.as_deref().is_some_and(|wanted| {
                                            !st.selected_model_id.as_deref().is_some_and(|actual| {
                                                acp_model_matches(agent_id, wanted, actual)
                                            })
                                        })
                                    {
                                        return Err("provider switch did not preserve the session and confirm the model".into());
                                    }
                                }
                                reply.clear();
                                let cmd = json!({"op":"prompt","text": prompt}).to_string();
                                if !mgr.handle_input(&sid, &cmd, &tx).await {
                                    return Err("prompt after provider switch rejected".into());
                                }
                                continue;
                            }
                            if !exercise_pi_resume || pi_restarted {
                                return Ok(());
                            }

                            phase = "pi_live_permission_downgrade";
                            session.handle_viewer_command(
                                ViewerCommand::SetPermissionMode { mode: "ask".into() },
                                &tx,
                            ).await;
                            if session.permission_mode() != AcpPermissionMode::Ask {
                                return Err("event=live_permission_downgrade_failed".into());
                            }

                            phase = "pi_restart_permission_downgrade";
                            session.handle_viewer_command(
                                ViewerCommand::SetPermissionMode { mode: "yolo".into() },
                                &tx,
                            ).await;
                            let (original_id, original_gen) = {
                                let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                                (st.acp_session_id.clone(), st.child_gen)
                            };
                            if original_id.is_none() || session.permission_mode() != AcpPermissionMode::Yolo {
                                return Err("event=pi_restart_precondition_failed".into());
                            }
                            session.restart_with_mode_and_continue(
                                AcpPermissionMode::Ask,
                                Some(prompt.clone()),
                            ).await;
                            {
                                let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
                                if st.acp_session_id != original_id
                                    || st.child_gen == original_gen
                                    || st.sleeping
                                    || st.mode_downgrade_blocked
                                    || st.mode_sync_pending
                                    || st.permission_mode != AcpPermissionMode::Ask
                                {
                                    return Err("event=pi_restart_did_not_restore_session_in_ask_mode".into());
                                }
                            }
                            reply.clear();
                            pi_restarted = true;
                            continue;
                        }
                        return Err(format!(
                            "event=turn_done expected_stop_reason={expected_stop_reason} expected_reply={expected_reply}"
                        ));
                    }
                    Some("turn_error") => {
                        let category = error_category(event["message"].as_str().unwrap_or_default());
                        let code = event["code"].as_i64();
                        return Err(format!("event=turn_error category={category} code={code:?}"));
                    }
                    Some("session_error") => {
                        let category = error_category(event["message"].as_str().unwrap_or_default());
                        return Err(format!("event=session_error category={category}"));
                    }
                    Some("agent_exited") => {
                        return Err("event=agent_exited".into());
                    }
                    Some("agent_status") if event["state"] == "exited" => {
                        let code = event["exit_code"].as_i64();
                        return Err(format!("event=agent_exited code={code:?}"));
                    }
                    _ => {}
                }
            }
            Err("event=channel_closed".into())
        })
        .await
        .unwrap_or_else(|_| Err("event=response_timeout".into()));
        let stderr_category = session
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_stderr_category;
        mgr.kill_session(&sid).await;
        match result {
            Ok(()) => eprintln!("[{agent_id}] expected reply confirmed"),
            Err(error) => failures.push(format!(
                "{agent_id}: stage={phase} {error} stderr_category={stderr_category:?} reply_bytes={}",
                reply.len()
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "ACP smoke failures: {}",
        failures.join(", ")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn queued_prompts_auto_merge_when_eligible_and_isolate_slash_commands() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("merge_adapter.py");
    let log_path = dir.path().join("prompts.jsonl");
    let gate_path = dir.path().join("release_turn1");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path

log_path = Path(os.environ["ACP_MERGE_LOG"])
gate_path = Path(os.environ["ACP_MERGE_GATE"])
turn = 0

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
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s-merge-1"}})
    elif method == "session/prompt":
        turn += 1
        blocks = params.get("prompt") or []
        text = blocks[0].get("text", "") if blocks else ""
        with log_path.open("a") as fh:
            fh.write(json.dumps({"turn": turn, "text": text}) + "\n")
        if turn == 1:
            while not gate_path.exists():
                time.sleep(0.01)
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
    )
    .unwrap();
    let cwd_str = dir.path().to_string_lossy().into_owned();
    let mgr = Arc::new(AcpManager::new(None));
    let mut desc = python_agent("claude", "Claude", &script);
    desc.env.insert("ACP_MERGE_LOG".into(), log_path.to_string_lossy().into_owned());
    desc.env.insert("ACP_MERGE_GATE".into(), gate_path.to_string_lossy().into_owned());
    let (sess, _tx, mut rx) = spawn_test_acp_ready(&mgr, "merge-drain-1", &cwd_str, desc).await;
    wait_test_acp_idle(&sess).await;

    // Start turn 1 (blocked on gate_path).
    sess.submit_prompt("turn one".into(), vec![], None, None).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !log_path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("turn 1 did not start");

    // Queue 2 normal messages (including a leading path, NOT a slash command),
    // followed by a slash command `/compact`, followed by 2 more normal messages.
    sess.submit_prompt("follow-up A".into(), vec![], None, None).await;
    sess.submit_prompt("/Users/liam/ai/shots/view-01.png check this".into(), vec![], None, None).await;
    sess.submit_prompt("/compact".into(), vec![], None, None).await;
    sess.submit_prompt("after compact 1".into(), vec![], None, None).await;
    sess.submit_prompt("after compact 2".into(), vec![], None, None).await;
    assert_eq!(sess.state.lock().unwrap().queued_prompts.len(), 5);

    // Release turn 1: expect 3 more turns (not 5!):
    //   turn 2 = "follow-up A\n\n/Users/liam/ai/shots/view-01.png check this"
    //   turn 3 = "/compact"
    //   turn 4 = "after compact 1\n\nafter compact 2"
    std::fs::write(&gate_path, "go").unwrap();
    for _ in 0..4 {
        wait_for_wake_event(&mut rx, "merge", "turn_done", |ev| ev["type"] == "turn_done").await;
    }
    wait_test_acp_idle(&sess).await;

    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4, "expected 4 turns total, got: {lines:?}");
    assert_eq!(lines[0]["text"], "turn one");
    assert_eq!(lines[1]["text"], "follow-up A\n\n/Users/liam/ai/shots/view-01.png check this");
    assert_eq!(lines[2]["text"], "/compact");
    assert_eq!(lines[3]["text"], "after compact 1\n\nafter compact 2");

    sess.kill().await;
}
