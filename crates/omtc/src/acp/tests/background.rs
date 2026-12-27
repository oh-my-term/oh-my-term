use super::*;

fn ready_state() -> SessionState {
    SessionState {
        running: true,
        acp_session_id: Some("sid-bg".into()),
        supports_load_session: true,
        child_gen: 1,
        background_tasks_gen: 1,
        ..Default::default()
    }
}

#[test]
fn holder_upgrade_requires_restorable_quiescent_sessions_without_idle_delay() {
    let mut st = ready_state();
    st.cwd = "/project".into();
    st.agent_state = "idle".into();
    st.last_activity_ms = now_ms();
    assert!(st.can_hibernate_for_upgrade());
    st.turn_active = true;
    assert!(!st.can_hibernate_for_upgrade());
    st.turn_active = false;
    st.background_tasks.insert("worker".into());
    assert!(!st.can_hibernate_for_upgrade());
    st.background_tasks.clear();
    st.sleeping = true;
    st.agent_state = "sleeping".into();
    assert!(st.can_hibernate_for_upgrade());
    st.auto_retry_pending = true;
    assert!(!st.can_hibernate_for_upgrade());
    st.auto_retry_pending = false;
    st.provider_switching = true;
    assert!(!st.can_hibernate_for_upgrade());
    st.provider_switching = false;
    st.keep_alive = true;
    assert!(!st.can_hibernate_for_upgrade());
    st.keep_alive = false;
    st.supports_load_session = false;
    assert!(!st.can_hibernate_for_upgrade());
}

#[cfg(unix)]
fn write_script(
    dir: &tempfile::TempDir,
    name: &str,
    src: &str,
) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, src).unwrap();
    path
}

#[test]
fn background_tasks_track_multiple_concurrent_ids_and_terminals() {
    let mut st = ready_state();
    st.last_activity_ms = 10;
    assert!(st.background_reap_eligible());

    assert!(st.record_background_task(1, "claude", "task-a", "started"));
    assert!(st.record_background_task(1, "claude", "task-b", "started"));
    assert_eq!(st.active_background_task_count(), 2);
    assert!(st.has_active_background_tasks());
    assert!(!st.background_reap_eligible());

    // Duplicate starts are deduplicated by the namespaced HashSet key.
    let before = st.last_activity_ms;
    assert!(st.record_background_task(1, "claude", "task-a", "started"));
    assert_eq!(st.active_background_task_count(), 2);
    assert!(st.last_activity_ms >= before);

    // Invented lifecycle names, blank/oversized ids, and stale generations are ignored.
    assert!(!st.record_background_task(1, "claude", "   ", "started"));
    assert!(!st.record_background_task(1, "claude", &"x".repeat(257), "started"));
    assert!(!st.record_background_task(1, "claude", "task-c", "task_started"));
    assert!(!st.record_background_task(1, "claude", "task-c", "task_progress"));
    assert!(!st.record_background_task(2, "claude", "task-c", "started"));
    assert_eq!(st.active_background_task_count(), 2);

    // Each terminal status clears only its own task.
    assert!(st.record_background_task(1, "claude", "task-a", "completed"));
    assert_eq!(st.active_background_task_count(), 1);
    assert!(st.has_active_background_tasks());
    assert!(st.record_background_task(1, "claude", "task-b", "failed"));
    assert_eq!(st.active_background_task_count(), 0);
    assert!(st.background_reap_eligible());

    assert!(st.record_background_task(1, "claude", "task-c", "stopped"));
    assert_eq!(st.active_background_task_count(), 0);
    assert!(st.background_reap_eligible());
}

#[test]
fn background_task_generation_and_explicit_lifecycle_gates() {
    let mut st = ready_state();
    assert!(st.record_background_task(1, "claude", "live", "started"));

    // A respawned child starts a new generation; old tasks are stale even before clear runs.
    st.child_gen = 2;
    assert!(!st.has_active_background_tasks());
    assert_eq!(st.active_background_task_count(), 0);
    assert!(!st.record_background_task(1, "claude", "late", "completed"));
    assert!(st.record_background_task(2, "claude", "new", "started"));
    assert_eq!(st.active_background_task_count(), 1);
    assert!(!st.background_tasks.contains("claude:live"));

    // Terminal-only notifications for an unknown id do not create active state.
    assert!(st.record_background_task(2, "claude", "ghost", "completed"));
    assert_eq!(st.active_background_task_count(), 1);

    for blocked in [
        |st: &mut SessionState| st.running = false,
        |st: &mut SessionState| st.sleeping = true,
        |st: &mut SessionState| st.resuming = true,
        |st: &mut SessionState| st.deleted = true,
    ] {
        let mut gated = ready_state();
        blocked(&mut gated);
        assert!(!gated.record_background_task(1, "claude", "blocked", "started"));
        assert!(!gated.has_active_background_tasks());
        assert!(!gated.record_tool_lifecycle(
            1,
            &json!({
                "toolCallId": "blocked-tool",
                "status": "in_progress",
                "rawInput": {"run_in_background": true}
            }),
        ));
        assert_eq!(gated.active_background_task_count(), 0);
    }

    let mut cleared = ready_state();
    assert!(cleared.record_background_task(1, "claude", "live", "started"));
    cleared.clear_background_tasks();
    assert!(!cleared.has_active_background_tasks());
    assert_eq!(cleared.active_background_task_count(), 0);
}

#[test]
fn idle_timeout_progression_waits_for_background_and_resets_after_completion() {
    let mut st = ready_state();
    let idle_ms = 10_000;
    st.last_activity_ms = 1_000;

    // Normal time progression before any background task.
    assert!(!st.idle_reap_eligible_now(10_999, idle_ms));
    assert!(st.idle_reap_eligible_now(11_000, idle_ms));

    // Active background tasks suppress reaping no matter how old the activity is.
    assert!(st.record_background_task(1, "claude", "bg", "started"));
    st.last_activity_ms = 1_000;
    assert!(!st.idle_reap_eligible_now(1_000_000, idle_ms));

    // Delivery of a background reply refreshes activity.
    st.note_background_activity();
    let refreshed = st.last_activity_ms;
    assert!(refreshed > 1_000);

    // Completion also refreshes activity and restores the idle timer from that point.
    st.last_activity_ms = 2_000;
    let before_complete = now_ms();
    assert!(st.record_background_task(1, "claude", "bg", "completed"));
    let completed_at = st.last_activity_ms;
    assert!(completed_at >= before_complete);
    assert!(st.background_reap_eligible());
    assert!(!st.idle_reap_eligible_now(completed_at.saturating_add(idle_ms - 1), idle_ms));
    assert!(st.idle_reap_eligible_now(completed_at.saturating_add(idle_ms), idle_ms));

    // Foreground turn activity and keep-alive still block reaping.
    st.turn_active = true;
    assert!(!st.idle_reap_eligible_now(u64::MAX, idle_ms));
    st.turn_active = false;
    st.keep_alive = true;
    assert!(!st.idle_reap_eligible_now(u64::MAX, idle_ms));
}

#[test]
fn tool_lifecycle_tracks_verifiable_background_signals_in_separate_namespace() {
    let mut st = ready_state();

    // Ordinary tool calls are ignored.
    assert!(!st.record_tool_lifecycle(
        1,
        &json!({"toolCallId": "plain", "status": "in_progress"}),
    ));
    assert_eq!(st.active_background_task_count(), 0);

    // A Claude task and a generic tool call can share an id without colliding:
    // the ACP tool_call completing must not cancel the real Claude task.
    assert!(st.record_background_task(1, "claude", "same-id", "started"));
    assert!(!st.record_tool_lifecycle(
        1,
        &json!({"toolCallId": "same-id", "status": "completed"}),
    ));
    assert_eq!(st.active_background_task_count(), 1);
    assert!(st.background_tasks.contains("claude:same-id"));
    assert!(st.has_active_background_tasks());

    // Explicit rawInput markers start tracking; duplicates stay deduplicated.
    assert!(st.record_tool_lifecycle(
        1,
        &json!({
            "toolCallId": "tc-1",
            "status": "in_progress",
            "rawInput": {"run_in_background": true}
        }),
    ));
    assert!(st.record_tool_lifecycle(
        1,
        &json!({"toolCallId": "tc-1", "status": "pending", "raw_input": {"background": true}}),
    ));
    assert_eq!(st.active_background_task_count(), 2);

    // Structured rawOutput identifiers are also verifiable signals.
    assert!(st.record_tool_lifecycle(
        1,
        &json!({
            "tool_call_id": "tc-2",
            "status": "in_progress",
            "raw_output": {"shell_id": "sh-9"}
        }),
    ));
    assert_eq!(st.active_background_task_count(), 3);

    // Titles and free-form text never activate tracking.
    assert!(!st.record_tool_lifecycle(
        1,
        &json!({
            "toolCallId": "tc-title",
            "status": "in_progress",
            "title": "run_in_background backgroundTaskId",
            "rawOutput": {"text": "backgroundTaskId: fake"}
        }),
    ));
    assert_eq!(st.active_background_task_count(), 3);

    // A terminal tool status clears only its own `tool:` key.
    assert!(st.record_tool_lifecycle(
        1,
        &json!({"toolCallId": "tc-1", "status": "completed"}),
    ));
    assert_eq!(st.active_background_task_count(), 2);
    assert!(st.background_tasks.contains("tool:tc-2"));
    assert!(st.background_tasks.contains("claude:same-id"));

    // Terminal status for an unknown/unmarked tool is ignored.
    assert!(!st.record_tool_lifecycle(
        1,
        &json!({"toolCallId": "plain", "status": "completed"}),
    ));
    assert!(!st.record_tool_lifecycle(
        1,
        &json!({
            "toolCallId": "tc-3",
            "status": "completed",
            "rawInput": {"background": true}
        }),
    ));
    assert!(!st.background_tasks.contains("tool:tc-3"));

    // Stale generation cannot remove the current task; matching terminal can.
    assert!(!st.record_tool_lifecycle(
        2,
        &json!({"toolCallId": "tc-2", "status": "failed"}),
    ));
    assert!(st.background_tasks.contains("tool:tc-2"));
    assert!(st.record_tool_lifecycle(
        1,
        &json!({"toolCallId": "tc-2", "status": "failed"}),
    ));
    assert!(!st.background_tasks.contains("tool:tc-2"));
    assert_eq!(st.active_background_task_count(), 1);

    assert!(st.record_background_task(1, "claude", "same-id", "stopped"));
    assert_eq!(st.active_background_task_count(), 0);
}

#[test]
fn tool_markers_accept_all_structured_id_fields_and_reject_non_true_flags() {
    for (idx, key) in [
        "agent_id",
        "agentId",
        "backgroundTaskId",
        "background_task_id",
        "shell_id",
        "task_id",
        "taskId",
    ]
    .iter()
    .enumerate()
    {
        let mut st = ready_state();
        assert!(
            st.record_tool_lifecycle(
                1,
                &json!({
                    "toolCallId": format!("raw-{idx}"),
                    "status": "in_progress",
                    "rawOutput": { (*key): format!("bg-{idx}") }
                }),
            ),
            "field {key} should be accepted"
        );
        assert_eq!(st.active_background_task_count(), 1);
    }

    let mut st = ready_state();
    assert!(!st.record_tool_lifecycle(
        1,
        &json!({
            "toolCallId": "not-bg",
            "status": "pending",
            "rawInput": {"run_in_background": false, "background": "true"}
        }),
    ));
    assert_eq!(st.active_background_task_count(), 0);
}

const MOCK_CLAUDE_BG_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading, time

sid = "s-claude-" + str(os.getpid())
tag = os.environ.get("BG_TAG", "t")
gate = os.environ.get("BG_GATE", "")
write_lock = threading.Lock()

def send(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def update(u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})

def emit_background():
    if gate:
        while not os.path.exists(gate):
            time.sleep(0.02)
    update({
        "sessionUpdate": "session_info_update",
        "_meta": {"omtBackgroundTask": {"task_id": "bg-" + tag, "state": "completed"}}
    })
    update({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "bg-reply-" + tag},
        "_meta": {"omtBackground": "11111111-2222-3333-4444-555555555555"}
    })

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": True}
        }})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif method == "session/load":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "_omt/stop_task":
        assert params == {"sessionId": sid, "taskId": "bg-" + tag}
        update({"sessionUpdate":"session_info_update", "_meta":{"omtBackgroundTask":{
            "task_id": "bg-" + tag, "state":"stopped"}}})
        send({"jsonrpc":"2.0","id":mid,"result":{}})
    elif method == "session/prompt":
        blocks = params.get("prompt") or []
        text = blocks[0].get("text", "") if blocks else ""
        if text == "start":
            update({
                "sessionUpdate": "session_info_update",
                "_meta": {"omtBackgroundTask": {"task_id": "bg-" + tag, "state": "started", "can_stop":True, "tool_call_id":"tc-"+tag}}
            })
            # The tool call is already completed while the real background task keeps running.
            update({
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-" + tag,
                "title": "Bash",
                "kind": "execute",
                "status": "completed",
                "rawInput": {"run_in_background": True}
            })
            update({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "fg-" + tag}
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
            if gate:
                threading.Thread(target=emit_background, daemon=True).start()
        elif text == "next":
            update({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "next-" + tag}
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        else:
            update({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "plain-" + tag}
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

const MOCK_CLAUDE_CRASH_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading, time

sid = "s-claude-crash-" + str(os.getpid())
write_lock = threading.Lock()

def send(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def update(u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": True}
        }})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif method == "session/load":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        blocks = params.get("prompt") or []
        text = blocks[0].get("text", "") if blocks else ""
        if text == "hold":
            update({
                "sessionUpdate": "session_info_update",
                "_meta": {"omtBackgroundTask": {"task_id": "bg-hold", "state": "started"}}
            })
            update({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "held"}
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif text == "crash":
            update({
                "sessionUpdate": "session_info_update",
                "_meta": {"omtBackgroundTask": {"task_id": "bg-crash", "state": "started"}}
            })
            update({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "before crash"}
            })
            sys.stdout.flush()
            os._exit(7)
"#;

#[cfg(unix)]
#[tokio::test]
async fn claude_background_task_blocks_reaping_forwards_and_persists_reply() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_bg.py", MOCK_CLAUDE_BG_SCRIPT);
    let gate = dir.path().join("release-background");
    let store = dir.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    let mgr = Arc::new(AcpManager::new_with_store_dir(store.clone()));
    let mut desc = python_agent("claude", "Claude", &script);
    desc.env.insert("BG_TAG".into(), "main".into());
    desc.env.insert("BG_GATE".into(), gate.to_string_lossy().into_owned());
    let (sess, _tx, mut rx) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-main",
        &dir.path().to_string_lossy(),
        desc,
    )
    .await;
    wait_test_acp_idle(&sess).await;

    sess.submit_prompt("start".into(), vec![], None, None).await;
    loop {
        let ev = recv_event(&mut rx).await;
        if ev["event"]["type"] == "turn_done" {
            break;
        }
    }
    {
        let st = sess.state.lock().unwrap();
        assert_eq!(st.agent_state, "idle");
        assert_eq!(st.active_background_task_count(), 1);
        assert!(st.has_active_background_tasks());
        assert!(!st.background_reap_eligible());
        assert!(!st.idle_reap_eligible_now(now_ms().saturating_add(10_000_000), 1_000));
        assert!(st.history.iter().all(|(ev, _)| {
            !ev.event.to_string().contains("omtBackgroundTask")
                && ev.event["text"].as_str() != Some("bg-reply-main")
        }));
    }
    assert!(!mgr.prepare_holder_upgrade());
    let activity_before = sess.state.lock().unwrap().last_activity_ms;
    tokio::time::sleep(Duration::from_millis(25)).await;

    // Releasing the background task is not a new user prompt: the reply must still arrive.
    std::fs::write(&gate, "go").unwrap();
    let mut background = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let ev = recv_event(&mut rx).await;
        let event = &ev["event"];
        if event["type"] == "agent_message_chunk" && event["text"] == "bg-reply-main" {
            background.push(event.clone());
            break;
        }
    }
    assert_eq!(background.len(), 1);
    assert_eq!(
        background[0]["turn_id"],
        "background-11111111-2222-3333-4444-555555555555"
    );
    {
        let st = sess.state.lock().unwrap();
        assert_eq!(st.active_background_task_count(), 0);
        assert!(st.background_reap_eligible());
        assert!(st.last_activity_ms > activity_before);
        let history_replies = st
            .history
            .iter()
            .filter(|(ev, _)| {
                ev.event["type"] == "agent_message_chunk"
                    && ev.event["text"] == "bg-reply-main"
            })
            .count();
        assert_eq!(history_replies, 1);
    }

    // Reply is persisted once in the disk JSONL archive.
    let archive_path = crate::acp::history_archive::persisted_history_archive_path(&store, &sess.id);
    let raw = std::fs::read_to_string(&archive_path).unwrap();
    let archived: Vec<Value> = raw
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert_eq!(
        archived
            .iter()
            .filter(|wire| {
                wire["event"]["type"] == "agent_message_chunk"
                    && wire["event"]["text"] == "bg-reply-main"
            })
            .count(),
        1
    );

    // No duplicate delivery after the initial forwarded reply.
    tokio::time::sleep(Duration::from_millis(100)).await;
    while let Ok(msg) = rx.try_recv() {
        let ev = decode_event(&msg);
        assert_ne!(ev["event"]["text"].as_str(), Some("bg-reply-main"));
    }

    // Foreground turns continue to work normally afterwards.
    sess.submit_prompt("next".into(), vec![], None, None).await;
    let mut saw_next = false;
    loop {
        let ev = recv_event(&mut rx).await;
        if ev["event"]["type"] == "agent_message_chunk" && ev["event"]["text"] == "next-main" {
            saw_next = true;
        }
        if ev["event"]["type"] == "turn_done" {
            break;
        }
    }
    assert!(saw_next);
    wait_test_acp_idle(&sess).await;
    let descriptor = sess.test_descriptor.lock().unwrap().clone();
    assert!(mgr.prepare_holder_upgrade());
    mgr.shutdown_all().await;
    let successor = AcpManager::new_with_store_dir(store.clone());
    let restored = successor.get_session("acp-bg-main").unwrap();
    assert!(restored.state.lock().unwrap().sleeping);
    assert!(successor.prepare_holder_upgrade());
    let backup = dir.path().join("saved-store");
    std::fs::rename(&store, &backup).unwrap();
    std::fs::write(&store, b"not a directory").unwrap();
    assert!(!successor.prepare_holder_upgrade());
    std::fs::remove_file(&store).unwrap();
    std::fs::rename(&backup, &store).unwrap();
    *restored.test_descriptor.lock().unwrap() = descriptor;
    let (tx, mut rx) = mpsc::channel(64);
    restored.subscribe_and_replay(tx, 0);
    while recv_event(&mut rx).await["event"]["type"] != "snapshot_end" {}
    restored.submit_prompt("next".into(), vec![], None, None).await;
    let mut answered = false;
    loop {
        let ev = recv_event(&mut rx).await;
        answered |= ev["event"]["text"] == "next-main";
        if ev["event"]["type"] == "turn_done" {
            break;
        }
    }
    assert!(answered);
    restored.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn claude_background_tasks_are_isolated_between_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_bg_iso.py", MOCK_CLAUDE_BG_SCRIPT);
    let gate_a = dir.path().join("release-a");
    let mgr = Arc::new(AcpManager::new(None));

    let mut desc_a = python_agent("claude", "Claude", &script);
    desc_a.env.insert("BG_TAG".into(), "a".into());
    desc_a.env.insert("BG_GATE".into(), gate_a.to_string_lossy().into_owned());
    let (sess_a, _tx_a, mut rx_a) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-iso-a",
        &dir.path().to_string_lossy(),
        desc_a,
    )
    .await;
    let mut desc_b = python_agent("claude", "Claude", &script);
    desc_b.env.insert("BG_TAG".into(), "b".into());
    let (sess_b, _tx_b, mut rx_b) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-iso-b",
        &dir.path().to_string_lossy(),
        desc_b,
    )
    .await;
    wait_test_acp_idle(&sess_a).await;
    wait_test_acp_idle(&sess_b).await;

    sess_a.submit_prompt("start".into(), vec![], None, None).await;
    loop {
        let ev = recv_event(&mut rx_a).await;
        if ev["event"]["type"] == "turn_done" {
            break;
        }
    }
    assert!(sess_a.state.lock().unwrap().has_active_background_tasks());
    assert!(!sess_b.state.lock().unwrap().has_active_background_tasks());
    assert!(sess_b.state.lock().unwrap().background_reap_eligible());

    sess_b.submit_prompt("plain".into(), vec![], None, None).await;
    let mut saw_plain = false;
    loop {
        let ev = recv_event(&mut rx_b).await;
        if ev["event"]["type"] == "agent_message_chunk" && ev["event"]["text"] == "plain-b" {
            saw_plain = true;
        }
        if ev["event"]["type"] == "turn_done" {
            break;
        }
    }
    assert!(saw_plain);
    assert!(sess_b.state.lock().unwrap().background_reap_eligible());

    std::fs::write(&gate_a, "go").unwrap();
    let mut reply_a = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let ev = recv_event(&mut rx_a).await;
        if ev["event"]["type"] == "agent_message_chunk" && ev["event"]["text"] == "bg-reply-a" {
            reply_a.push(ev["event"].clone());
            break;
        }
    }
    assert_eq!(reply_a.len(), 1);

    // Session B must never see session A's background reply, live or in history.
    tokio::time::sleep(Duration::from_millis(100)).await;
    while let Ok(msg) = rx_b.try_recv() {
        let ev = decode_event(&msg);
        assert_ne!(ev["event"]["text"].as_str(), Some("bg-reply-a"));
    }
    {
        let b = sess_b.state.lock().unwrap();
        assert!(b.history.iter().all(|(ev, _)| {
            ev.event.to_string().find("bg-reply-a").is_none()
                && ev.event.to_string().find("bg-a").is_none()
        }));
    }
    sess_a.kill().await;
    sess_b.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn reaper_race_guard_rejects_stale_snapshots_and_respects_background_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_crash.py", MOCK_CLAUDE_CRASH_SCRIPT);
    let mgr = Arc::new(AcpManager::new(None));
    let desc = python_agent("claude", "Claude", &script);
    let (sess, _tx, _rx) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-race",
        &dir.path().to_string_lossy(),
        desc,
    )
    .await;
    wait_test_acp_idle(&sess).await;
    let generation = sess.state.lock().unwrap().child_gen;

    sess.handle_session_update(
        json!({"update": {
            "sessionUpdate": "session_info_update",
            "_meta": {"omtBackgroundTask": {"task_id": "bg-race", "state": "started"}}
        }}),
        generation,
    );
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 1);

    // Direct idle sleep and the planner guard both refuse while background work is active.
    sess.sleep_idle_with_reason("idle_timeout").await;
    {
        let st = sess.state.lock().unwrap();
        assert!(st.running);
        assert!(!st.sleeping);
        assert_eq!(st.child_gen, generation);
        assert_eq!(st.active_background_task_count(), 1);
    }
    let stale_last = sess.state.lock().unwrap().last_activity_ms;
    assert!(
        !sess
            .sleep_reaped_if_eligible("idle_timeout", stale_last.saturating_sub(1), generation, 0)
            .await
    );
    assert!(
        !sess
            .sleep_reaped_if_eligible("idle_timeout", stale_last, generation.saturating_add(1), 0)
            .await
    );
    assert!(!sess.state.lock().unwrap().sleeping);

    sess.handle_session_update(
        json!({"update": {
            "sessionUpdate": "session_info_update",
            "_meta": {"omtBackgroundTask": {"task_id": "bg-race", "state": "completed"}}
        }}),
        generation,
    );
    let (last, current_gen) = {
        let st = sess.state.lock().unwrap();
        assert_eq!(st.active_background_task_count(), 0);
        assert!(st.background_reap_eligible());
        (st.last_activity_ms, st.child_gen)
    };

    // Stale activity timestamp or stale child generation cannot reap the session.
    assert!(
        !sess
            .sleep_reaped_if_eligible("idle_timeout", last.saturating_sub(1), current_gen, 0)
            .await
    );
    assert!(
        !sess
            .sleep_reaped_if_eligible("idle_timeout", last, current_gen.saturating_sub(1), 0)
            .await
    );
    assert!(!sess.state.lock().unwrap().sleeping);

    // Exact snapshot with the idle threshold reached succeeds and clears tasks.
    assert!(
        sess.sleep_reaped_if_eligible("idle_timeout", last, current_gen, 0)
            .await
    );
    {
        let st = sess.state.lock().unwrap();
        assert!(st.sleeping);
        assert!(st.running);
        assert_eq!(st.child_gen, current_gen.saturating_add(1));
        assert_eq!(st.active_background_task_count(), 0);
    }
    sess.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn explicit_kill_and_process_exit_clear_background_tasks_and_ignore_stale_events() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_crash.py", MOCK_CLAUDE_CRASH_SCRIPT);
    let mgr = Arc::new(AcpManager::new(None));

    // Explicit stop: kill clears active tasks and increments generation.
    let desc = python_agent("claude", "Claude", &script);
    let (sess, _tx, mut rx) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-kill",
        &dir.path().to_string_lossy(),
        desc.clone(),
    )
    .await;
    wait_test_acp_idle(&sess).await;
    sess.submit_prompt("hold".into(), vec![], None, None).await;
    loop {
        let ev = recv_event(&mut rx).await;
        if ev["event"]["type"] == "turn_done" {
            break;
        }
    }
    assert!(sess.state.lock().unwrap().has_active_background_tasks());
    let old_gen = sess.state.lock().unwrap().child_gen;
    sess.kill().await;
    {
        let st = sess.state.lock().unwrap();
        assert!(!st.running);
        assert_eq!(st.agent_state, "exited");
        assert_eq!(st.active_background_task_count(), 0);
        assert!(!st.has_active_background_tasks());
        assert!(st.child_gen > old_gen);
    }
    sess.handle_session_update(
        json!({"update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "stale-after-kill"},
            "_meta": {"omtBackground": "11111111-2222-3333-4444-555555555555"}
        }}),
        old_gen,
    );
    sess.handle_session_update(
        json!({"update": {"sessionUpdate": "session_info_update",
            "_meta": {"omtBackgroundTask": {"task_id": "bg-hold", "state": "started"}}}}),
        old_gen + 1,
    );
    {
        let st = sess.state.lock().unwrap();
        assert_eq!(st.active_background_task_count(), 0);
        assert!(
            st.history
                .iter()
                .all(|(ev, _)| ev.event.to_string().find("stale-after-kill").is_none())
        );
    }

    // Process exit: a resumable Claude child exiting unexpectedly transitions to
    // sleeping and clears tracked tasks at the new generation.
    let desc2 = python_agent("claude", "Claude", &script);
    let (sess2, _tx2, mut rx2) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-crash",
        &dir.path().to_string_lossy(),
        desc2,
    )
    .await;
    wait_test_acp_idle(&sess2).await;
    let crash_gen = sess2.state.lock().unwrap().child_gen;
    sess2.submit_prompt("crash".into(), vec![], None, None).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let done = {
            let st = sess2.state.lock().unwrap();
            st.sleeping
                && !st.has_active_background_tasks()
                && st.active_background_task_count() == 0
                && st.child_gen > crash_gen
        };
        if done || tokio::time::Instant::now() >= deadline {
            assert!(done, "child exit did not clear background state");
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Drain any events emitted by the crashed turn.
    while let Ok(msg) = rx2.try_recv() {
        let ev = decode_event(&msg);
        assert_ne!(ev["event"]["text"].as_str(), Some("stale-after-crash"));
    }
    let sleeping_gen = sess2.state.lock().unwrap().child_gen;
    sess2.handle_session_update(
        json!({"update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "stale-after-crash"},
            "_meta": {"omtBackground": "11111111-2222-3333-4444-555555555555"}
        }}),
        crash_gen,
    );
    sess2.handle_session_update(
        json!({"update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "stale-after-crash"},
            "_meta": {"omtBackground": "11111111-2222-3333-4444-555555555555"}
        }}),
        sleeping_gen,
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    while let Ok(msg) = rx2.try_recv() {
        let ev = decode_event(&msg);
        assert_ne!(ev["event"]["text"].as_str(), Some("stale-after-crash"));
    }
    {
        let st = sess2.state.lock().unwrap();
        assert_eq!(st.active_background_task_count(), 0);
        assert!(
            st.history
                .iter()
                .all(|(ev, _)| ev.event.to_string().find("stale-after-crash").is_none())
        );
    }
    sess2.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn background_meta_requires_current_session_and_rejects_replay_and_stale_gen() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_meta.py", MOCK_CLAUDE_CRASH_SCRIPT);
    let mgr = Arc::new(AcpManager::new(None));
    let desc = python_agent("claude", "Claude", &script);
    let (sess, _tx, _rx) =
        spawn_test_acp_ready(&mgr, "acp-bg-meta", &dir.path().to_string_lossy(), desc).await;
    wait_test_acp_idle(&sess).await;
    let (sid, child_gen) = {
        let st = sess.state.lock().unwrap();
        (st.acp_session_id.clone().unwrap(), st.child_gen)
    };
    assert!(child_gen > 0);
    let stale_gen = child_gen - 1;
    let task_update = |task_id: &str, state: &str, session_id: Option<&str>| {
        let mut params = json!({"update": {
            "sessionUpdate": "session_info_update",
            "_meta": {"omtBackgroundTask": {"task_id": task_id, "state": state}}
        }});
        if let Some(sid) = session_id {
            params["sessionId"] = json!(sid);
        }
        params
    };

    // Explicit mismatched sessionId and stale generations/replays are dropped.
    sess.handle_session_update(task_update("bg-meta", "started", Some("other")), child_gen);
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 0);
    sess.handle_session_update(task_update("bg-meta", "started", Some(&sid)), stale_gen);
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 0);
    sess.state.lock().unwrap().replaying_history = true;
    sess.handle_session_update(task_update("bg-meta", "started", Some(&sid)), child_gen);
    sess.state.lock().unwrap().replaying_history = false;
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 0);

    // Missing sessionId remains compatible; matching sessionId drives lifecycle.
    sess.handle_session_update(task_update("bg-meta", "started", None), child_gen);
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 1);
    sess.handle_session_update(task_update("bg-meta", "completed", Some("other")), child_gen);
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 1);
    sess.handle_session_update(task_update("bg-meta", "completed", Some(&sid)), child_gen);
    assert_eq!(sess.state.lock().unwrap().active_background_task_count(), 0);

    // Autonomous background reply: drop mismatches, replay, and stale generations.
    let reply_update = |session_id: Option<&str>| {
        let mut params = json!({"update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "bg-cross"},
            "_meta": {"omtBackground": "11111111-2222-3333-4444-555555555555"}
        }});
        if let Some(sid) = session_id {
            params["sessionId"] = json!(sid);
        }
        params
    };
    {
        let mut st = sess.state.lock().unwrap();
        st.pending_text = None;
        st.last_activity_ms = 10;
    }
    sess.handle_session_update(reply_update(Some("other")), child_gen);
    sess.handle_session_update(reply_update(Some(&sid)), stale_gen);
    for (replaying, suppress) in [(true, false), (false, true)] {
        {
            let mut st = sess.state.lock().unwrap();
            st.replaying_history = replaying;
            st.suppress_replay_updates = suppress;
        }
        sess.handle_session_update(reply_update(Some(&sid)), child_gen);
        let st = sess.state.lock().unwrap();
        assert!(st.pending_text.is_none());
        assert_eq!(st.last_activity_ms, 10);
    }
    {
        let mut st = sess.state.lock().unwrap();
        st.replaying_history = false;
        st.suppress_replay_updates = false;
    }
    // Missing id is accepted compatibly, then the matching id is accepted too.
    sess.handle_session_update(reply_update(None), child_gen);
    assert!(sess.state.lock().unwrap().pending_text.is_some());
    sess.state.lock().unwrap().pending_text = None;
    sess.state.lock().unwrap().last_activity_ms = 10;
    sess.handle_session_update(reply_update(Some(&sid)), child_gen);
    {
        let st = sess.state.lock().unwrap();
        assert_eq!(
            st.pending_text.as_ref().map(|p| p.turn_id.as_str()),
            Some("background-11111111-2222-3333-4444-555555555555")
        );
        assert!(st.last_activity_ms > 10);
    }
    sess.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn resume_handoff_reports_failure_when_sibling_stays_awake() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_handoff.py", MOCK_CLAUDE_CRASH_SCRIPT);
    let mgr = Arc::new(AcpManager::new(None));
    let desc = python_agent("claude", "Claude", &script);
    let (sess, _tx, _rx) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-handoff",
        &dir.path().to_string_lossy(),
        desc,
    )
    .await;
    wait_test_acp_idle(&sess).await;
    let sid = sess.state.lock().unwrap().acp_session_id.clone().unwrap();
    // keep_alive blocks the manual sleep path while still holding the target.
    sess.state.lock().unwrap().keep_alive = true;
    let err = mgr
        .release_conflicting_session_for_resume("exclude-me", "claude", &sid)
        .await
        .unwrap_err();
    assert!(err.contains("currently busy"), "unexpected error: {err}");
    assert!(!sess.state.lock().unwrap().sleeping);
    sess.kill().await;
}

#[test]
fn side_question_keeps_plan_and_text_but_not_raw_tool_calls() {
    let mut st = ready_state();
    st.latest_plan = Some(json!({"entries":[{"status":"completed","content":"verified"}]}));
    for ev in [
        json!({"type":"user_message","text":"progress?"}),
        json!({"type":"tool_call","raw_input":{"command":"private"}}),
        json!({"type":"agent_thought_chunk","text":"internal"}),
        json!({"type":"agent_message_chunk","text":"ready"}),
    ] {
        st.emit_event(ev);
    }
    let snapshot = st.side_question_context();
    assert_eq!(snapshot["messages"], json!([["user","progress?"],["assistant","ready"]]));
    st.history.clear();
    assert_eq!(st.side_question_context()["plan"], json!([["completed","verified"]]));
}

#[test]
fn background_controls_are_bound_to_the_live_task_session_and_generation() {
    let mut st = ready_state();
    st.acp_session_id = Some("current".into());
    let task = json!({"can_stop":true,"tool_call_id":"call1"});
    st.update_claude_task(st.child_gen, &task, "worker", "started");
    assert!(st.check_stop_task("current", "worker").is_ok());
    assert!(st.check_stop_task("other", "worker").is_err());
    assert!(st.check_stop_task("current", "call1").is_err());
    assert_eq!(st.claude_tasks[0]["tool_call_id"], "call1");
    st.update_claude_task(st.child_gen, &task, "worker", "completed");
    assert!(st.check_stop_task("current", "worker").is_err());
    assert_eq!(st.claude_tasks.len(), 1);
    st.update_claude_task(st.child_gen, &task, "other", "started");
    st.child_gen += 1;
    assert!(st.check_stop_task("current", "other").is_err());
    st.clear_background_tasks();
    assert!(st.claude_tasks.is_empty());
}

#[test]
fn parallel_tools_finish_independently_even_for_non_background_calls() {
    let mut st = ready_state();
    st.turn_active = true;
    for (id, status, remaining) in [
        ("long", "in_progress", 1), ("short", "pending", 2),
        ("short", "completed", 1), ("long", "cancelled", 0),
    ] {
        st.record_tool_lifecycle(st.child_gen, &json!({"toolCallId":id,"status":status}));
        assert_eq!(st.running_tool_ids.len(), remaining);
        assert!(!st.has_active_background_tasks());
    }
}

#[tokio::test]
async fn claude_live_task_survives_resubscribe_and_stop_is_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_bg.py", MOCK_CLAUDE_BG_SCRIPT);
    let mgr = Arc::new(AcpManager::new(None));
    let (sess, _, _rx) = spawn_test_acp_ready(
        &mgr, "tasks", dir.path().to_str().unwrap(), python_agent("claude", "Claude", &script),
    ).await;
    wait_test_acp_idle(&sess).await;
    sess.submit_prompt("start".into(), vec![], None, None).await;
    wait_test_acp_idle(&sess).await;
    let (tx, mut rx) = mpsc::channel(128);
    assert!(mgr.subscribe_and_replay("tasks", tx.clone(), 0));
    let begin = recv_event(&mut rx).await;
    let task = &begin["event"]["background_tasks"][0];
    assert_eq!(task["id"], "bg-t");
    assert_eq!(task["can_stop"], true);
    while recv_event(&mut rx).await["event"]["type"] != "snapshot_end" {}
    let sid = &begin["event"]["acp_session_id"];
    for id in ["wrong", "bg-t"] {
        let cmd = json!({"op":"stop_background_task","session_id":sid,"task_id":id});
        assert!(mgr.handle_input("tasks", &cmd.to_string(), &tx).await);
        loop {
            let event = recv_event(&mut rx).await;
            if event["event"]["type"] == "task_stop_result" {
                assert_eq!(event["event"]["ok"], id == "bg-t");
                break;
            }
        }
    }
    {
        let st = sess.state.lock().unwrap();
        assert!(!st.has_active_background_tasks());
        assert_eq!(st.claude_tasks[0]["state"], "stopped");
        assert_eq!(st.agent_state, "idle");
    }
    sess.kill().await;
}

#[test]
fn background_permission_scope_enforces_work_and_session_guards() {
    let mut st = ready_state();
    // Completely idle: no permission scope.
    assert_eq!(st.permission_scope_for_request(1), None);

    // Side question (/btw) is read-only and must not authorize tool permissions.
    assert!(st.record_background_task(1, "side", "btw", "started"));
    assert!(st.has_active_background_tasks());
    assert!(!st.has_tool_background_work());
    assert_eq!(st.permission_scope_for_request(1), None);
    assert!(st.record_background_task(1, "side", "btw", "completed"));
    assert!(st.background_reap_eligible());

    // Active Claude background task authorizes background permissions.
    let task = json!({"kind": "child"});
    st.update_claude_task(1, &task, "agent-1", "started");
    let bg_scope = st.permission_scope_for_request(1).unwrap();
    assert_eq!(bg_scope, PermissionScope::Background("background".into()));
    assert!(st.permission_scope_still_valid(1, &bg_scope));

    // Stale generation, replay, sleeping, or deleted must fail closed.
    assert_eq!(st.permission_scope_for_request(2), None);
    assert!(!st.permission_scope_still_valid(2, &bg_scope));
    st.replaying_history = true;
    assert_eq!(st.permission_scope_for_request(1), None);
    assert!(!st.permission_scope_still_valid(1, &bg_scope));
    st.replaying_history = false;

    // Task completes, autonomous continuation turn starts -> still authorized under its turn id.
    st.update_claude_task(1, &task, "agent-1", "completed");
    assert_eq!(st.permission_scope_for_request(1), None);
    let bg_turn_id = "11111111-2222-3333-4444-555555555555";
    st.update_claude_background_turn(1, bg_turn_id, "started");
    assert!(!st.background_reap_eligible());
    assert_eq!(
        st.permission_scope_for_request(1),
        Some(PermissionScope::Background(format!("background-{bg_turn_id}"))),
    );
    st.update_claude_background_turn(1, bg_turn_id, "completed");
    assert!(st.background_reap_eligible());
    assert_eq!(st.permission_scope_for_request(1), None);

    // Foreground turn cancelled fails closed for foreground requests.
    st.turn_active = true;
    st.active_turn_id = Some("t-1".into());
    assert_eq!(
        st.permission_scope_for_request(1),
        Some(PermissionScope::Foreground("t-1".into())),
    );
    st.turn_cancelled = true;
    assert_eq!(st.permission_scope_for_request(1), None);
}

const MOCK_CLAUDE_BG_PERM_SCRIPT: &str = r#"import json, os, sys, threading, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sid = "claude-bg-perm-sid"
gate = os.environ["BG_GATE"]
mode = os.environ.get("TEST_CASE", "yolo")
rpc_replies = {}
reply_cv = threading.Condition()

def request_perm(rpc_id, tool_call_id, title):
    send({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "method": "session/request_permission",
        "params": {
            "sessionId": sid,
            "toolCall": {"toolCallId": tool_call_id, "title": title, "kind": "execute"},
            "options": [
                {"optionId": "allow_always", "name": "Always Allow", "kind": "allow_always"},
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
            ],
        },
    })
    with reply_cv:
        while rpc_id not in rpc_replies:
            reply_cv.wait()
        return rpc_replies.pop(rpc_id)["result"]["outcome"]

def bg_worker():
    while not os.path.exists(gate):
        time.sleep(0.01)
    if mode == "yolo":
        # Phase A: background subagent runs while foreground turn is already idle.
        out_subagent = request_perm(101, "tc-subagent", "subagent bash")
        # Subagent finishes and autonomous continuation turn starts.
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "session_info_update", "_meta": {
                "omtBackgroundTask": {"task_id": "agent-1", "state": "completed"}
            }}
        }})
        bg_turn = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "session_info_update", "_meta": {
                "omtBackgroundTurn": {"turn_id": bg_turn, "state": "started"}
            }}
        }})
        # Phase B: main Claude runs verification bash during autonomous continuation turn.
        out_cont = request_perm(102, "tc-cont", "continuation bash")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": f"sub={out_subagent.get('outcome')}:{out_subagent.get('optionId')} cont={out_cont.get('outcome')}:{out_cont.get('optionId')}"},
                "_meta": {"omtBackground": bg_turn}
            }
        }})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "session_info_update", "_meta": {
                "omtBackgroundTurn": {"turn_id": bg_turn, "state": "completed"}
            }}
        }})
        # Phase C: completely idle now -> unsolicited permission MUST be cancelled.
        out_idle = request_perm(103, "tc-idle", "unsolicited idle bash")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": f"idle={out_idle.get('outcome')}"},
                "_meta": {"omtBackground": "bbbbbbbb-cccc-dddd-eeee-ffffffffffff"}
            }
        }})
    elif mode == "ask":
        out_manual = request_perm(201, "tc-manual", "manual bg bash")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": f"manual={out_manual.get('outcome')}:{out_manual.get('optionId')}"},
                "_meta": {"omtBackground": "cccccccc-dddd-eeee-ffff-000000000000"}
            }
        }})
        # Send a second permission request, then stop the background task while it is pending.
        def stop_soon():
            time.sleep(0.05)
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "session_info_update", "_meta": {
                    "omtBackgroundTask": {"task_id": "agent-1", "state": "stopped"}
                }}
            }})
        threading.Thread(target=stop_soon, daemon=True).start()
        out_orphan = request_perm(202, "tc-orphan", "orphan bg bash")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": f"orphan={out_orphan.get('outcome')}"},
                "_meta": {"omtBackground": "dddddddd-eeee-ffff-0000-111111111111"}
            }
        }})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "method" not in msg and "id" in msg:
        with reply_cv:
            rpc_replies[msg["id"]] = msg
            reply_cv.notify_all()
        continue
    m = msg.get("method")
    mid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentInfo": {"name": "MockClaudePerm", "version": "0.16.2"},
            "agentCapabilities": {"loadSession": True},
        }})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "sessionId": sid,
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    {"id": "default", "name": "Default"},
                    {"id": "bypassPermissions", "name": "Bypass Permissions"},
                ],
            },
        }})
    elif m == "session/prompt":
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "session_info_update", "_meta": {
                "omtBackgroundTask": {"task_id": "agent-1", "state": "started", "kind": "child"}
            }}
        }})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        threading.Thread(target=bg_worker, daemon=True).start()
"#;

#[cfg(unix)]
#[tokio::test]
async fn claude_background_subagent_and_continuation_turn_permissions_in_yolo_and_idle_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_bg_perm.py", MOCK_CLAUDE_BG_PERM_SCRIPT);
    let gate = dir.path().join("go");
    let mgr = Arc::new(AcpManager::new(None));
    let mut desc = python_agent("claude", "Claude", &script);
    desc.env.insert("BG_GATE".into(), gate.to_string_lossy().into_owned());
    desc.env.insert("TEST_CASE".into(), "yolo".into());
    let (tx, mut rx) = mpsc::channel(256);
    let (sess, _) = mgr
        .create_session_with_descriptor_checked(
            "acp-bg-perm-yolo".into(),
            "Claude BG YOLO".into(),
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
    wait_test_acp_idle(&sess).await;

    sess.submit_prompt("start".into(), vec![], None, None).await;
    while recv_event(&mut rx).await["event"]["type"] != "turn_done" {}
    assert_eq!(sess.state.lock().unwrap().agent_state, "idle");
    assert!(sess.state.lock().unwrap().has_tool_background_work());

    std::fs::write(&gate, "1").unwrap();
    let mut saw_work = None;
    let mut saw_idle = None;
    let mut saw_cont_perm_turn = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && (saw_work.is_none() || saw_idle.is_none()) {
        let ev = recv_event(&mut rx).await;
        let event = &ev["event"];
        if event["type"] == "permission_request" && event["tool_call_id"] == "tc-cont" {
            saw_cont_perm_turn = event["turn_id"].as_str().map(str::to_string);
        }
        if event["type"] == "agent_message_chunk" {
            if let Some(t) = event["text"].as_str() {
                if t.starts_with("sub=") {
                    saw_work = Some(t.to_string());
                } else if t.starts_with("idle=") {
                    saw_idle = Some(t.to_string());
                }
            }
        }
    }
    assert_eq!(saw_work.as_deref(), Some("sub=selected:allow cont=selected:allow"));
    assert_eq!(
        saw_cont_perm_turn.as_deref(),
        Some("background-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
    );
    assert_eq!(saw_idle.as_deref(), Some("idle=cancelled"));
    assert!(sess.state.lock().unwrap().background_reap_eligible());
    sess.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn claude_background_permission_prompts_in_ask_mode_and_cancels_when_task_stops() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_script(&dir, "claude_bg_perm_ask.py", MOCK_CLAUDE_BG_PERM_SCRIPT);
    let gate = dir.path().join("go-ask");
    let mgr = Arc::new(AcpManager::new(None));
    let mut desc = python_agent("claude", "Claude", &script);
    desc.env.insert("BG_GATE".into(), gate.to_string_lossy().into_owned());
    desc.env.insert("TEST_CASE".into(), "ask".into());
    let (sess, tx, mut rx) = spawn_test_acp_ready(
        &mgr,
        "acp-bg-perm-ask",
        &dir.path().to_string_lossy(),
        desc,
    )
    .await;
    wait_test_acp_idle(&sess).await;

    sess.submit_prompt("start".into(), vec![], None, None).await;
    while recv_event(&mut rx).await["event"]["type"] != "turn_done" {}

    std::fs::write(&gate, "1").unwrap();
    // First background permission arrives and prompts the user in Ask mode.
    let req_id = loop {
        let ev = recv_event(&mut rx).await;
        if ev["event"]["type"] == "permission_request" && ev["event"]["tool_call_id"] == "tc-manual" {
            assert_eq!(ev["event"]["turn_id"], "background");
            break ev["event"]["request_id"].as_str().unwrap().to_string();
        }
    };
    let reply = json!({
        "op": "permission",
        "request_id": req_id,
        "option_id": "allow",
    });
    assert!(mgr.handle_input("acp-bg-perm-ask", &reply.to_string(), &tx).await);

    let mut saw_manual = None;
    let mut saw_orphan = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && (saw_manual.is_none() || saw_orphan.is_none()) {
        let ev = recv_event(&mut rx).await;
        let event = &ev["event"];
        if event["type"] == "agent_message_chunk" {
            if let Some(t) = event["text"].as_str() {
                if t.starts_with("manual=") {
                    saw_manual = Some(t.to_string());
                } else if t.starts_with("orphan=") {
                    saw_orphan = Some(t.to_string());
                }
            }
        }
    }
    assert_eq!(saw_manual.as_deref(), Some("manual=selected:allow"));
    assert_eq!(saw_orphan.as_deref(), Some("orphan=cancelled"));
    wait_test_acp_idle(&sess).await;
    assert!(sess.state.lock().unwrap().pending_permissions.is_empty());
    assert!(sess.state.lock().unwrap().background_reap_eligible());
    sess.kill().await;
}

const MOCK_CODEX_AUTONOMOUS_GOAL_SCRIPT: &str = r#"
import json, os, sys, threading, time

sid = "codex-goal-thread-1"
gate = os.environ["GOAL_GATE"]
done_gate = os.environ["GOAL_DONE_GATE"]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def autonomous_goal_worker():
    while not os.path.exists(gate):
        time.sleep(0.02)
    # Codex native Goal runner starts an autonomous turn without session/prompt.
    send({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "session_info_update",
            "_meta": {"codex": {"threadStatus": {"type": "active", "activeFlags": []}}},
        },
    }})
    send({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "tool_call",
            "toolCallId": "tc-goal-1",
            "title": "Guardian Review",
            "status": "in_progress",
        },
    }})
    time.sleep(0.05)
    send({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc-goal-1",
            "status": "completed",
        },
    }})
    send({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "goal-turn-progress"},
        },
    }})
    while not os.path.exists(done_gate):
        time.sleep(0.02)
    send({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": sid,
        "update": {
            "sessionUpdate": "session_info_update",
            "_meta": {"codex": {"threadStatus": {"type": "idle"}}},
        },
    }})

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    m = msg.get("method")
    mid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentInfo": {"name": "MockCodexGoal", "version": "2.16.0"},
            "agentCapabilities": {"loadSession": True},
        }})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif m == "session/prompt":
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        threading.Thread(target=autonomous_goal_worker, daemon=True).start()
    elif m == "session/cancel":
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {
                "sessionUpdate": "session_info_update",
                "_meta": {"codex": {"threadStatus": {"type": "idle"}}},
            },
        }})
"#;

#[test]
fn parse_codex_thread_status_handles_active_idle_and_other() {
    assert_eq!(
        parse_codex_thread_status(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"codex": {"threadStatus": {"type": "active", "activeFlags": []}}}
        })),
        Some(CodexThreadStatus::Active)
    );
    assert_eq!(
        parse_codex_thread_status(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"codex": {"threadStatus": {"type": "idle"}}}
        })),
        Some(CodexThreadStatus::Idle)
    );
    assert_eq!(
        parse_codex_thread_status(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {"codex": {"threadStatus": {"type": "systemError"}}}
        })),
        Some(CodexThreadStatus::Other)
    );
    assert_eq!(
        parse_codex_thread_status(&json!({"sessionUpdate": "session_info_update"})),
        None
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_autonomous_goal_turn_tracks_running_state_and_persists_on_idle() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let script = write_script(&dir, "codex_goal.py", MOCK_CODEX_AUTONOMOUS_GOAL_SCRIPT);
    let gate = dir.path().join("go");
    let done_gate = dir.path().join("done");
    let mgr = Arc::new(AcpManager::new_with_store_dir(store_dir.clone()));
    let mut desc = python_agent("codex", "Codex", &script);
    desc.env.insert("GOAL_GATE".into(), gate.to_string_lossy().into_owned());
    desc.env.insert("GOAL_DONE_GATE".into(), done_gate.to_string_lossy().into_owned());
    let (sess, _tx, mut rx) = spawn_test_acp_ready(
        &mgr,
        "acp-codex-autonomous-goal",
        &dir.path().to_string_lossy(),
        desc,
    )
    .await;
    wait_test_acp_idle(&sess).await;

    sess.submit_prompt("start goal".into(), vec![], None, None).await;
    while recv_event(&mut rx).await["event"]["type"] != "turn_done" {}
    wait_test_acp_idle(&sess).await;

    // Trigger autonomous Codex Goal turn after session/prompt already returned.
    std::fs::write(&gate, "1").unwrap();
    let mut states = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let ev = recv_event(&mut rx).await;
        if ev["event"]["type"] == "agent_status"
            && let Some(s) = ev["event"]["state"].as_str()
        {
            states.push(s.to_string());
        }
        if ev["event"]["type"] == "agent_message_chunk"
            && ev["event"]["text"] == "goal-turn-progress"
        {
            break;
        }
    }
    assert!(states.contains(&"thinking".to_string()), "expected thinking state, got {states:?}");
    assert!(states.contains(&"running_tool".to_string()), "expected running_tool state, got {states:?}");
    {
        let st = sess.state.lock().unwrap();
        assert!(st.autonomous_turn_active);
        assert_eq!(st.agent_state, "thinking");
        assert!(!st.background_reap_eligible());
        assert!(!st.can_hibernate_for_upgrade());
    }

    // Complete autonomous turn via threadStatus=idle -> returns to idle and persists.
    std::fs::write(&done_gate, "1").unwrap();
    wait_test_acp_idle(&sess).await;
    {
        let st = sess.state.lock().unwrap();
        assert!(!st.autonomous_turn_active);
        assert_eq!(st.agent_state, "idle");
        assert!(st.background_reap_eligible());
    }
    let persisted = std::fs::read_to_string(store_dir.join("acp-codex-autonomous-goal.json")).unwrap();
    assert!(persisted.contains("goal-turn-progress"));
    sess.kill().await;
}
