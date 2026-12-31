use super::*;

#[test]
fn paste_image_reader_rejects_other_sessions_attachments() {
    let dir = omtc_lib::file_ops::verify_paste_drop_dir().unwrap();
    let own_file = dir.join("acp-sid_A-1700000000-shot.png");
    let other_file = dir.join("acp-sid_B-1700000000-shot.png");
    std::fs::write(&own_file, b"\x89PNG\r\n\x1a\nhello").unwrap();
    std::fs::write(&other_file, b"\x89PNG\r\n\x1a\nsecret").unwrap();
    // Unregistered file must be rejected even if the filename matches the prefix.
    let deny_unregistered = read_uploaded_paste_image_b64("sid_A", own_file.to_str().unwrap());
    omtc_lib::file_ops::record_completed_paste_upload("sid_A", &own_file);
    omtc_lib::file_ops::record_completed_paste_upload("sid_B", &other_file);
    let ok_own = read_uploaded_paste_image_b64("sid_A", own_file.to_str().unwrap());
    let deny_other = read_uploaded_paste_image_b64("sid_A", other_file.to_str().unwrap());
    let _ = std::fs::remove_file(&own_file);
    let _ = std::fs::remove_file(&other_file);
    assert!(
        deny_unregistered.is_none(),
        "unregistered file in paste dir must be rejected"
    );
    assert!(ok_own.is_some(), "same-session completed upload should be readable");
    assert!(
        deny_other.is_none(),
        "attachment uploaded for sid_B must be rejected when read by sid_A"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_queued_rolls_back_when_persist_fails() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("acp-sessions");
    std::fs::create_dir_all(&store_dir).unwrap();
    let rec = PersistedAcpSession {
        v: 1,
        id: "acp-q-ro".into(),
        name: "qtest".into(),
        agent_id: "fake".into(),
        agent_name: "Fake".into(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        permission_mode: "ask".into(),
        acp_session_id: Some("sid-ro".into()),
        supports_load_session: true,
        queued_prompts: vec![QueuedPrompt {
            delivery_unknown: false,
            continuation: false,
            auto_retry_attempt: 0,
            goal_rev: None,
            queue_id: "q-1".into(),
            text: "keep me".into(),
            attachments: Vec::new(),
            created_at_ms: 1,
            provider_id: None,
            provider_bound: false,
            client_req_id: None,
            merged_client_req_ids: Vec::new(),
        }],
        next_seq: 1,
        next_turn_id: 1,
        next_perm_id: 1,
        next_queue_id: 2,
        ..Default::default()
    };
    std::fs::write(
        persisted_session_path(&store_dir, "acp-q-ro"),
        serde_json::to_vec(&rec).unwrap(),
    )
    .unwrap();
    let mgr = AcpManager::new_with_store_dir(store_dir.clone());
    let sess = mgr.get_session("acp-q-ro").unwrap();
    // Make store_dir read-only so NamedTempFile::new_in fails.
    std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    let cancel_cmd = json!({ "op": "cancel_queued", "queue_id": "q-1" }).to_string();
    assert!(mgr.handle_input(&sess.id, &cancel_cmd, &tx).await);
    // Restore permissions before asserting so tempdir cleanup succeeds.
    std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let remaining = sess.state.lock().unwrap().queued_prompts.len();
    assert_eq!(remaining, 1, "failed persist must roll back queued prompt removal");
    // Ensure no queue_update confirmation was emitted.
    while let Ok(msg) = rx.try_recv() {
        let ev = decode_event(&msg);
        assert_ne!(ev["event"]["type"], "queue_update");
    }
}

#[tokio::test]
async fn live_history_reports_floor_only_when_events_are_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let rec = PersistedAcpSession {
        v: 1,
        id: "live-history-floor".into(),
        agent_id: "codex".into(),
        explicitly_killed: true,
        ..Default::default()
    };
    AcpSession::write_record_to_disk(dir.path(), &rec.id, &rec).unwrap();
    let mgr = AcpManager::new_with_store_dir(dir.path().to_owned());
    let session = mgr.get_session(&rec.id).unwrap();
    // Exercise RAM-only eviction reporting when no disk archive backs the session.
    session.state.lock().unwrap().history_archive = None;
    let (tx, mut rx) = mpsc::channel(4);
    session.subscribe_and_replay_with_epoch(tx, 0, None, MAX_HISTORY_PAGE_EVENTS, false, None);
    let begin = recv_through(&mut rx, "snapshot_end").await;
    let epoch = &begin[0]["event"]["history_epoch"];
    for seq in 1..=MAX_HISTORY_EVENTS as u64 + 1 {
        session.emit_event(json!({ "type": "user_message", "text": "a" }));
        let row = recv_event(&mut rx).await;
        assert_eq!(row["seq"], seq);
        if seq <= MAX_HISTORY_EVENTS as u64 {
            assert!(row.get("history_floor").is_none());
        } else {
            assert_eq!(row["history_floor"], 2);
            assert_eq!(row["history_epoch"], *epoch);
        }
    }
    let mut floor = 2;
    let mut jumped = false;
    for _ in 0..80 {
        session.emit_event(json!({
            "type": "user_message", "text": "x".repeat(MAX_TEXT_FIELD_BYTES)
        }));
        let row = recv_event(&mut rx).await;
        let current = row["history_floor"].as_u64().unwrap();
        assert_eq!(current, session.state.lock().unwrap().history_floor());
        assert!(current > floor);
        jumped |= current > floor + 1;
        floor = current;
    }
    assert!(jumped, "byte pressure can evict more than one event at a time");
}

#[tokio::test]
async fn disk_archive_retains_history_past_ram_eviction_and_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let rec = PersistedAcpSession {
        v: 1,
        id: "disk-archive-full".into(),
        agent_id: "codex".into(),
        explicitly_killed: true,
        ..Default::default()
    };
    AcpSession::write_record_to_disk(dir.path(), &rec.id, &rec).unwrap();
    let mgr = AcpManager::new_with_store_dir(dir.path().to_owned());
    let session = mgr.get_session(&rec.id).unwrap();

    let total = MAX_HISTORY_EVENTS as u64 + 60;
    session.emit_event(json!({ "type": "user_message", "turn_id": "t-1", "text": "first-question" }));
    session.emit_event(json!({
        "type": "tool_call",
        "tool_call_id": "tc-old",
        "turn_id": "t-1",
        "title": "old-tool",
        "raw_output": "archived-detail-payload",
    }));
    for seq in 3..=total {
        session.emit_event(json!({
            "type": "agent_thought_chunk",
            "turn_id": "t-2",
            "text": format!("thought-{seq}"),
        }));
    }

    // RAM evicted early events, while disk archive keeps floor at 1.
    {
        let st = session.state.lock().unwrap();
        assert!(st.history.front().unwrap().0.seq > 1);
        assert_eq!(st.history_floor(), 1);
    }

    let (tx, mut rx) = mpsc::channel(4);
    let send = |request: Value| {
        mgr.dispatch_input(rec.id.clone(), request.to_string(), tx.clone());
    };
    send(json!({ "op": "sync", "history_page_size": 96 }));
    let snap = recv_through(&mut rx, "snapshot_end").await;
    let begin = &snap[0]["event"];
    assert_eq!(begin["history_floor"], 1);
    let epoch = begin["history_epoch"].as_str().unwrap().to_owned();

    // Page across the RAM / disk-archive boundary and down to seq 1.
    let mut cursor = snap
        .iter()
        .find(|e| e["seq"].as_u64().unwrap_or(0) > 0)
        .unwrap()["seq"]
        .as_u64()
        .unwrap();
    let mut seq1_event = None;
    while cursor > 1 {
        send(json!({
            "op": "history_page",
            "before_seq": cursor,
            "history_epoch": epoch,
            "request_id": format!("pg-{cursor}"),
            "limit": 96,
        }));
        let page = recv_event(&mut rx).await;
        let ev = &page["event"];
        assert_eq!(ev["type"], "history_page");
        assert_eq!(ev["history_floor"], 1);
        let rows = ev["events"].as_array().unwrap();
        assert!(!rows.is_empty());
        assert_eq!(rows.last().unwrap()["seq"].as_u64().unwrap(), cursor - 1);
        let first = rows.first().unwrap()["seq"].as_u64().unwrap();
        assert_eq!(first + rows.len() as u64, cursor);
        if first == 1 {
            seq1_event = Some(rows.first().unwrap().clone());
        }
        cursor = first;
    }
    assert_eq!(seq1_event.unwrap()["event"]["text"], "first-question");

    // Detail lookup for RAM-evicted seq 2 still succeeds from disk archive.
    send(json!({
        "op": "history_detail",
        "history_epoch": epoch,
        "seqs": [2],
        "request_id": "d-old",
    }));
    let detail = recv_event(&mut rx).await;
    assert_eq!(detail["event"]["type"], "history_detail");
    assert_eq!(detail["event"]["events"][0]["seq"], 2);
    assert_eq!(
        detail["event"]["events"][0]["event"]["raw_output"],
        "archived-detail-payload"
    );

    // Persist snapshot (only saves last 500 events in .json) and simulate omtc restart.
    session.persist_to_disk().unwrap();
    drop(rx);
    drop(tx);
    drop(session);
    drop(mgr);

    let mgr2 = AcpManager::new_with_store_dir(dir.path().to_owned());
    let session2 = mgr2.get_session(&rec.id).unwrap();
    {
        let st = session2.state.lock().unwrap();
        assert_eq!(st.history_floor(), 1);
        assert!(st.history.len() <= MAX_PERSISTED_HISTORY_EVENTS);
        assert_eq!(st.restored_history.as_ref().unwrap().first, 1);
    }
    let (ev1, _) = session2
        .state
        .lock()
        .unwrap()
        .history_archive
        .as_ref()
        .unwrap()
        .read_event(1)
        .unwrap();
    assert_eq!(ev1.event["text"], "first-question");

    // Purging the session removes both snapshot .json and .history.jsonl.
    assert!(mgr2.purge_session(&rec.id).await);
    assert!(!persisted_session_path(dir.path(), &rec.id).exists());
    assert!(
        !crate::acp::history_archive::persisted_history_archive_path(dir.path(), &rec.id)
            .exists()
    );
}

#[test]
fn commit_loaded_session_resets_disk_archive_when_replacing_history() {
    let dir = tempfile::tempdir().unwrap();
    let archive_path =
        crate::acp::history_archive::persisted_history_archive_path(dir.path(), "reload-reset");
    let mut st = SessionState {
        next_seq: 1,
        history_epoch: "ep-1".into(),
        history_archive: Some(crate::acp::history_archive::AcpHistoryArchive::create_fresh(
            archive_path.clone(),
        )),
        ..Default::default()
    };
    st.emit_event(json!({ "type": "user_message", "text": "stale-1" }));
    st.emit_event(json!({ "type": "user_message", "text": "stale-2" }));
    assert_eq!(st.history_archive.as_ref().unwrap().last_seq(), Some(2));

    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "agent-sid-1".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({}),
        replayed_events: vec![json!({ "type": "user_message", "text": "replayed-1" })],
        was_fork: false,
        preserve_history: false,
        fork_parent: None,
        silent: false,
        new_epoch: "ep-2".into(),
        synced_name: None,
    });

    let reopened = crate::acp::history_archive::AcpHistoryArchive::open_or_load(archive_path);
    assert_eq!(reopened.floor(), Some(1));
    assert_eq!(reopened.last_seq(), Some(2));
    assert_eq!(reopened.read_event(1).unwrap().0.event["text"], "replayed-1");
    assert_eq!(
        reopened.read_event(2).unwrap().0.event["type"],
        "system_notice"
    );

    // Silent backfill skips the Loaded historical session system_notice and is a no-op on empty replay.
    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "agent-sid-1".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({}),
        replayed_events: vec![json!({ "type": "user_message", "text": "silent-replayed-1" })],
        was_fork: false,
        preserve_history: false,
        fork_parent: None,
        silent: true,
        new_epoch: "ep-3".into(),
        synced_name: None,
    });
    assert_eq!(st.history.len(), 1);
    assert_eq!(st.history[0].0.event["text"], "silent-replayed-1");

    st.commit_loaded_session(LoadedSessionCommit {
        resolved_sid: "agent-sid-1".into(),
        target_cwd: "/tmp".into(),
        ready_override: None,
        meta: json!({}),
        replayed_events: Vec::new(),
        was_fork: false,
        preserve_history: true,
        fork_parent: None,
        silent: true,
        new_epoch: "ep-4".into(),
        synced_name: None,
    });
    assert_eq!(st.history_epoch, "ep-3", "empty silent backfill must not churn epoch");
    assert_eq!(st.history.len(), 1);
}

#[tokio::test]
async fn paged_history_preserves_retained_events_and_bounds_detail_replies() {
    let dir = tempfile::tempdir().unwrap();
    let history = (101..=600).map(|seq| {
        let event = match seq {
            597 => json!({"type":"user_message", "text":"开始", "turn_id":"t-1"}),
            598 => json!({
                "type":"tool_call", "tool_call_id":"a", "turn_id":"t-1",
                "kind":"edit", "title":"修改文件", "raw_input":{"path":"a.rs"},
                "locations":[{"path":"a.rs"}], "content":[{"type":"text", "text":"内容"}],
            }),
            599 => json!({
                "type":"tool_call_update", "tool_call_id":"a", "turn_id":"t-1",
                "status":"completed", "raw_output":"大".repeat(90_000),
            }),
            600 => json!({
                "type":"tool_call", "tool_call_id":"b", "title":"AskUserQuestion",
                "raw_input":{"questions":[{"question":"继续吗？","options":["是","否"]}]},
                "raw_output":"额外输出",
            }),
            _ => json!({"type":"agent_thought_chunk", "turn_id":"t-1", "text":"思考".repeat(400)}),
        };
        AcpWireEvent::new(seq, event)
    }).collect();
    let record = PersistedAcpSession {
        v: 1,
        id: "paged".into(),
        agent_id: "codex".into(),
        explicitly_killed: true,
        ready_event: Some(json!({"type":"session_ready", "agent_id":"codex"})),
        history,
        ..Default::default()
    };
    AcpSession::write_record_to_disk(dir.path(), &record.id, &record).unwrap();
    let mgr = AcpManager::new_with_store_dir(dir.path().to_owned());
    let (legacy, mut old_rx) = mpsc::channel(4);
    assert!(mgr.subscribe_and_replay(&record.id, legacy.clone(), 0));
    let original = recv_through(&mut old_rx, "snapshot_end").await;
    assert!(original[0]["event"].get("history_paged").is_none());
    let full: Vec<_> = original.iter().filter(|e| e["seq"] != 0).collect();
    assert_eq!(json!(full), json!(record.history));

    let (tx, mut rx) = mpsc::channel(4);
    let send = |request: Value| {
        mgr.dispatch_input(record.id.clone(), request.to_string(), tx.clone());
    };
    send(json!({"op":"sync", "history_page_size":96}));
    let recent = recv_through(&mut rx, "snapshot_end").await;
    let begin = &recent[0]["event"];
    assert_eq!(begin["history_paged"], true);
    assert_eq!(begin["history_floor"], 101);
    assert_eq!(begin["first_seq"], 505);
    assert_eq!(begin["latest_seq"], 600);
    assert_eq!(recent[1]["event"]["type"], "session_ready");
    let epoch = &begin["history_epoch"];
    let old_bytes = serde_json::to_vec(&original).unwrap().len();
    let new_bytes = serde_json::to_vec(&recent).unwrap().len();
    println!("ACP 首屏完整事件 {old_bytes} 字节，分页摘要 {new_bytes} 字节");
    assert!(new_bytes < old_bytes / 10);
    let read = json!({
        "op":"history_detail", "history_epoch":epoch, "seqs":[598], "request_id":"other",
    })
    .to_string();
    let (outsider, mut outsider_rx) = mpsc::channel(1);
    for viewer in [&legacy, &outsider] {
        assert!(mgr.handle_input(&record.id, &read, viewer).await);
    }
    assert!(outsider_rx.try_recv().is_err());
    let mut all: Vec<_> = recent.iter().filter(|e| e["seq"] != 0).cloned().collect();
    assert_eq!(all.len(), 96);
    while all[0]["seq"] != 101 {
        let before = all[0]["seq"].as_u64().unwrap();
        let request = json!({
            "op":"history_page", "before_seq":before, "history_epoch":epoch,
            "request_id":format!("p-{before}"), "limit":1000,
        });
        send(request.clone());
        let page = recv_event(&mut rx).await;
        assert_eq!(page["seq"], 0);
        let ev = &page["event"];
        assert_eq!(ev["type"], "history_page");
        assert_eq!(ev["request_id"], request["request_id"]);
        assert_eq!(ev["before_seq"], before);
        assert_eq!(ev["history_epoch"], *epoch);
        assert_eq!(ev["history_floor"], 101);
        let rows = ev["events"].as_array().unwrap();
        assert!((1..=96).contains(&rows.len()));
        assert_eq!(rows.last().unwrap()["seq"], before - 1);
        all.splice(0..0, rows.iter().cloned());
    }
    for (wire, source) in all.iter().zip(&record.history) {
        assert_eq!(wire["seq"], source.seq);
        assert_eq!(wire["ts"], source.ts);
        let event = &wire["event"];
        if source.seq == 597 {
            assert_eq!(event, &source.event);
        } else {
            assert_eq!(event["detail_deferred"], true);
            for field in ["text", "locations", "content", "raw_output"] {
                assert!(event.get(field).is_none());
            }
        }
    }
    assert_eq!(all.len(), 500);
    assert!(all[497]["event"].get("raw_input").is_none());
    assert_eq!(all[497]["event"]["title"], "修改文件");
    assert_eq!(all[498]["event"]["status"], "completed");
    assert_eq!(all[499]["event"]["interactive"], true);
    assert_eq!(
        all[499]["event"]["raw_input"],
        record.history[499].event["raw_input"]
    );

    for (seqs, expected) in [
        (vec![100, 598], vec![598]),
        (vec![599, 598, 598, 101], vec![101, 598]),
        (vec![599, 600], vec![599]),
        (vec![600], vec![600]),
    ] {
        send(json!({
            "op":"history_detail", "request_id":"d", "history_epoch":epoch, "seqs":seqs,
        }));
        let detail = recv_event(&mut rx).await;
        assert_eq!(detail["seq"], 0);
        assert!(serde_json::to_vec(&detail).unwrap().len() < 512 * 1024);
        let events: Vec<_> = expected.iter().map(|i| &record.history[i - 101]).collect();
        assert_eq!(
            detail["event"],
            json!({
                "type":"history_detail", "history_epoch":epoch, "request_id":"d", "events":events,
            })
        );
    }
    for (mut request, error) in [
        (
            json!({"op":"history_detail", "seqs":[100]}),
            "history_unavailable",
        ),
        (
            json!({"op":"history_detail", "seqs":[597]}),
            "history_unavailable",
        ),
        (
            json!({"op":"history_detail", "seqs":vec![101; 33]}),
            "invalid_cursor",
        ),
        (
            json!({"op":"history_page", "before_seq":0, "limit":5}),
            "invalid_cursor",
        ),
        (
            json!({"op":"history_page", "before_seq":600, "limit":0}),
            "invalid_cursor",
        ),
        (
            json!({"op":"history_page", "before_seq":602, "limit":5}),
            "invalid_cursor",
        ),
        (
            json!({"op":"history_page", "before_seq":600, "limit":5, "history_epoch":"old"}),
            "history_epoch_mismatch",
        ),
        (
            json!({"op":"history_detail", "seqs":[599], "history_epoch":"old"}),
            "history_epoch_mismatch",
        ),
    ] {
        request["request_id"] = "e".into();
        if request.get("history_epoch").is_none() {
            request["history_epoch"] = epoch.clone();
        }
        send(request);
        let result = recv_event(&mut rx).await;
        assert_eq!(result["event"]["error"], error);
        assert_eq!(result["event"]["events"], json!([]));
    }
    assert!(old_rx.try_recv().is_err());
    for (after, effective, first) in [(599, 599, 600), (101, 0, 505), (600, 600, 0)] {
        send(json!({
            "op":"sync", "history_page_size":96, "history_epoch":epoch, "after_seq":after,
            "sync_request_id":"requested",
        }));
        let delta = recv_through(&mut rx, "snapshot_end").await;
        assert_eq!(delta[0]["event"]["sync_request_id"], "requested");
        assert_eq!(
            delta.last().unwrap()["event"]["sync_request_id"],
            "requested"
        );
        assert_eq!(delta[0]["event"]["after_seq"], effective);
        assert_eq!(delta[0]["event"]["first_seq"], first);
        assert_eq!(delta.last().unwrap()["event"]["latest_seq"], 600);
    }
    let session = mgr.get_session(&record.id).unwrap();
    let resume = |after| {
        json!({
            "op":"sync", "history_page_size":43, "history_epoch":epoch,
            "after_seq":after, "resume_history":true,
        })
        .to_string()
    };
    assert!(mgr.handle_input(&record.id, &resume(209), &tx).await);
    let begin = recv_event(&mut rx).await;
    assert_eq!(begin["event"]["after_seq"], 209);
    assert_eq!(begin["event"]["first_seq"], 210);
    session.emit_event(json!({"type":"agent_message_chunk", "text":"实时尾部"}));
    let replay = recv_through(&mut rx, "snapshot_end").await;
    assert_eq!(replay.last().unwrap()["event"]["latest_seq"], 600);
    let seqs: Vec<_> = replay
        .iter()
        .filter_map(|row| row["seq"].as_u64())
        .filter(|seq| *seq > 0)
        .collect();
    assert_eq!(seqs, (210..=600).collect::<Vec<_>>());
    let live = recv_event(&mut rx).await;
    assert_eq!(live["seq"], 601);
    assert_eq!(live["event"]["text"], "实时尾部");

    assert!(mgr.handle_input(&record.id, &resume(99), &tx).await);
    let reset = recv_through(&mut rx, "snapshot_end").await;
    assert_eq!(reset[0]["event"]["after_seq"], 0);
    assert_eq!(reset[0]["event"]["first_seq"], 559);

    // 同一 writer 上中止尚未发送完的回放，再由最新请求接手。
    assert!(mgr.handle_input(&record.id, &resume(209), &tx).await);
    assert_eq!(recv_event(&mut rx).await["event"]["after_seq"], 209);
    assert!(mgr.handle_input(&record.id, &resume(590), &tx).await);
    let replaced = recv_through(&mut rx, "snapshot_end").await;
    let authoritative = replaced
        .iter()
        .position(|row| row["event"]["type"] == "snapshot_begin")
        .unwrap();
    assert_eq!(replaced[authoritative]["event"]["after_seq"], 590);
    let seqs: Vec<_> = replaced[authoritative..]
        .iter()
        .filter_map(|row| row["seq"].as_u64())
        .filter(|seq| *seq > 0)
        .collect();
    assert_eq!(seqs, (591..=601).collect::<Vec<_>>());
}

#[tokio::test]
async fn delta_sync_sends_only_new_events_and_resets_on_epoch_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("acp-sessions");
    std::fs::create_dir_all(&store_dir).unwrap();
    let rec = PersistedAcpSession {
        v: 1,
        id: "acp-delta-1".into(),
        name: "delta".into(),
        agent_id: "fake".into(),
        agent_name: "Fake".into(),
        cwd: tmp.path().to_string_lossy().into_owned(),
        permission_mode: "ask".into(),
        acp_session_id: Some("sid-delta".into()),
        supports_load_session: true,
        explicitly_killed: true,
        selected_model_id: Some("claude-sonnet-4-5".into()),
        history_epoch: "epoch-abc-123".into(),
        next_seq: 4,
        next_turn_id: 2,
        next_perm_id: 1,
        next_queue_id: 1,
        history: vec![
            AcpWireEvent {
                v: 1,
                seq: 1,
                ts: 100,
                event: json!({ "type": "user_message", "turn_id": "t-1", "text": "hi" }),
            },
            AcpWireEvent {
                v: 1,
                seq: 2,
                ts: 101,
                event: json!({ "type": "agent_message_chunk", "turn_id": "t-1", "text": "hello" }),
            },
            AcpWireEvent {
                v: 1,
                seq: 3,
                ts: 102,
                event: json!({ "type": "turn_done", "turn_id": "t-1", "stop_reason": "end_turn" }),
            },
        ],
        ..Default::default()
    };
    std::fs::write(
        persisted_session_path(&store_dir, "acp-delta-1"),
        serde_json::to_vec(&rec).unwrap(),
    )
    .unwrap();
    let mgr = AcpManager::new_with_store_dir(store_dir);
    let sess = mgr.get_session("acp-delta-1").unwrap();
    let live_epoch = sess.state.lock().unwrap().history_epoch.clone();
    assert_ne!(
        live_epoch, "epoch-abc-123",
        "disk recovery must mint a fresh history_epoch so crash-diverged viewers resync cleanly"
    );

    for (epoch, after_seq, expected) in [
        (live_epoch.as_str(), 2, vec![3]),
        ("epoch-abc-123", 0, vec![1, 2, 3]),
    ] {
        let (tx, mut rx) = mpsc::channel(1);
        sess.subscribe_and_replay_with_epoch(tx, 2, Some(epoch), 0, false, None);
        let begin = recv_event(&mut rx).await;
        assert_eq!(begin["event"]["type"], "snapshot_begin");
        assert_eq!(begin["event"]["after_seq"], after_seq);
        assert_eq!(begin["event"]["history_epoch"], live_epoch);
        assert_eq!(begin["event"]["selected_model_id"], "claude-sonnet-4-5");
        for seq in expected {
            assert_eq!(recv_event(&mut rx).await["seq"], seq);
        }
        assert_eq!(recv_event(&mut rx).await["event"]["type"], "queue_update");
        assert_eq!(recv_event(&mut rx).await["event"]["type"], "keep_alive_update");
        assert_eq!(recv_event(&mut rx).await["event"]["type"], "auto_retry_update");
        assert_eq!(recv_event(&mut rx).await["event"]["type"], "edit_capability_update");
        assert_eq!(recv_event(&mut rx).await["event"]["type"], "snapshot_end");
    }

    let (paged, mut paged_rx) = mpsc::channel(1);
    sess.subscribe_and_replay_with_epoch(paged, 0, None, MAX_HISTORY_PAGE_EVENTS, false, None);
    let replay = recv_through(&mut paged_rx, "snapshot_end").await;
    assert_eq!(
        replay[0]["event"]["restored_history"],
        json!({"epoch":"epoch-abc-123", "first":1, "through":3})
    );
    drop(paged_rx);

    let (tx, mut rx) = mpsc::channel(1);
    sess.subscribe_and_replay(tx.clone(), 1);
    let writer = sess.state.lock().unwrap().subscribers.last().unwrap().writer.clone();
    let in_flight = writer.lock().await;
    let page = json!({
        "op":"history_page", "history_epoch":live_epoch,
        "before_seq":3, "limit":1, "request_id":"old-view",
    })
    .to_string();
    assert!(mgr.handle_input(&sess.id, &page, &tx).await);
    sess.subscribe_and_replay(tx.clone(), 0);
    sess.subscribe_and_replay_with_epoch(tx, 3, Some(&live_epoch), 0, false, None);
    tokio::task::yield_now().await;
    assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    drop(in_flight);
    // Saturate before the single-threaded runtime can run the pump.
    for _ in 0..=SUBSCRIBER_QUEUE_CAP {
        sess.emit_event(json!({ "type": "agent_message_chunk", "text": "live" }));
    }
    for kind in [
        "snapshot_begin",
        "queue_update",
        "keep_alive_update",
        "auto_retry_update",
        "edit_capability_update",
        "snapshot_end",
        "resync_required",
    ] {
        assert_eq!(recv_event(&mut rx).await["event"]["type"], kind);
    }
    tokio::task::yield_now().await;
    assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn resubscribe_preserves_paged_history_and_summarizes_available_commands() {
    let dir = tempfile::tempdir().unwrap();
    let big_commands: Vec<Value> = (0..120)
        .map(|i| json!({"name": format!("cmd_{i}"), "description": "d".repeat(260)}))
        .collect();
    let mut history = Vec::new();
    let mut seq = 1u64;
    for i in 0..10 {
        history.push(AcpWireEvent {
            v: 1,
            seq,
            ts: 1000 + seq,
            event: json!({"type": "user_message", "text": format!("user-{i}")}),
        });
        seq += 1;
        history.push(AcpWireEvent {
            v: 1,
            seq,
            ts: 1000 + seq,
            event: json!({"type": "available_commands", "commands": big_commands}),
        });
        seq += 1;
        history.push(AcpWireEvent {
            v: 1,
            seq,
            ts: 1000 + seq,
            event: json!({"type": "agent_message_chunk", "text": format!("reply-{i}")}),
        });
        seq += 1;
    }
    let record = PersistedAcpSession {
        v: 1,
        id: "acp-resub-paged".into(),
        agent_id: "claude".into(),
        explicitly_killed: true,
        latest_commands: Some(json!([{"name": "rename", "description": "Rename"}])),
        history,
        ..Default::default()
    };
    AcpSession::write_record_to_disk(dir.path(), &record.id, &record).unwrap();
    let mgr = AcpManager::new_with_store_dir(dir.path().to_owned());
    let (tx, mut rx) = mpsc::channel(8);

    // 1. First subscribe with paging: all 30 events must fit in page 1 because historical
    //    available_commands (10 * ~34 KB) are summarized to tiny placeholders.
    mgr.dispatch_input(
        record.id.clone(),
        json!({"op": "sync", "history_page_size": 96}).to_string(),
        tx.clone(),
    );
    let page1 = recv_through(&mut rx, "snapshot_end").await;
    assert_eq!(page1[0]["event"]["history_paged"], true);
    assert_eq!(page1[0]["event"]["first_seq"], 1);
    assert_eq!(page1[0]["event"]["latest_seq"], 30);
    let epoch = page1[0]["event"]["history_epoch"].as_str().unwrap().to_owned();
    let live_cmds = page1
        .iter()
        .find(|e| e["seq"] == 0 && e["event"]["type"] == "available_commands")
        .expect("latest_commands replay");
    assert_eq!(live_cmds["event"]["commands"][0]["name"], "rename");
    let hist_cmds: Vec<_> = page1
        .iter()
        .filter(|e| e["seq"] != 0 && e["event"]["type"] == "available_commands")
        .collect();
    assert_eq!(hist_cmds.len(), 10);
    for ev in hist_cmds {
        assert_eq!(ev["event"]["commands_omitted"], true);
        assert!(ev["event"].get("commands").is_none());
    }

    // 2. Re-subscribe with history_page_size = 0 (like acp_resubscribe / snapshot):
    //    must preserve paged mode and continue answering history_page requests.
    assert!(mgr.subscribe_and_replay(&record.id, tx.clone(), 0));
    let resub = recv_through(&mut rx, "snapshot_end").await;
    assert_eq!(resub[0]["event"]["history_paged"], true);

    mgr.dispatch_input(
        record.id.clone(),
        json!({
            "op": "history_page",
            "history_epoch": epoch,
            "before_seq": 15,
            "limit": 5,
            "request_id": "after-resub",
        })
        .to_string(),
        tx.clone(),
    );
    let reply = recv_event(&mut rx).await;
    assert_eq!(reply["event"]["type"], "history_page");
    assert_eq!(reply["event"]["request_id"], "after-resub");
    assert_eq!(reply["event"]["events"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn fork_parent_history_chain_pages_across_generations_serves_details_and_degrades_on_delete() {
    let dir = tempfile::tempdir().unwrap();
    let write_archive = |sid: &str, events: &[AcpWireEvent]| {
        let mut archive = crate::acp::history_archive::AcpHistoryArchive::create_fresh(
            crate::acp::history_archive::persisted_history_archive_path(dir.path(), sid),
        );
        for ev in events {
            archive.append_encoded(ev.seq, &ev.encode());
        }
    };

    // Grandparent G: seq 1..=5 (seq 3 has deferred tool detail).
    let gp_events: Vec<AcpWireEvent> = vec![
        AcpWireEvent::new(1, json!({"type": "user_message", "turn_id": "t-1", "text": "gp q1"})),
        AcpWireEvent::new(2, json!({"type": "agent_message_chunk", "turn_id": "t-1", "text": "gp a1"})),
        AcpWireEvent::new(
            3,
            json!({
                "type": "tool_call",
                "turn_id": "t-1",
                "tool_call_id": "gp-tc-1",
                "title": "Read file",
                "status": "completed",
                "raw_output": "secret-gp-tool-payload",
            }),
        ),
        AcpWireEvent::new(4, json!({"type": "user_message", "turn_id": "t-2", "text": "gp q2"})),
        AcpWireEvent::new(5, json!({"type": "agent_message_chunk", "turn_id": "t-2", "text": "gp a2"})),
    ];
    write_archive("sid-gp", &gp_events);
    AcpSession::write_record_to_disk(
        dir.path(),
        "sid-gp",
        &PersistedAcpSession {
            v: 2,
            id: "sid-gp".into(),
            name: "Grandparent".into(),
            agent_id: "codex".into(),
            acp_session_id: Some("acp-gp".into()),
            explicitly_killed: true,
            history_epoch: "ep-gp".into(),
            next_seq: 6,
            history: gp_events.clone(),
            ..Default::default()
        },
    )
    .unwrap();

    // Parent P forked from G at cutoff_seq=5: own seq 6..=8 (zero copy of G).
    let p_events: Vec<AcpWireEvent> = vec![
        AcpWireEvent::new(6, json!({"type": "system_notice", "kind": "session_forked", "parent_session_id": "sid-gp", "parent_name": "Grandparent", "cutoff_seq": 5, "text": "Branched from \"Grandparent\"."})),
        AcpWireEvent::new(7, json!({"type": "user_message", "turn_id": "t-1", "text": "p q1"})),
        AcpWireEvent::new(8, json!({"type": "agent_message_chunk", "turn_id": "t-1", "text": "p a1"})),
    ];
    write_archive("sid-p", &p_events);
    AcpSession::write_record_to_disk(
        dir.path(),
        "sid-p",
        &PersistedAcpSession {
            v: 2,
            id: "sid-p".into(),
            name: "Parent".into(),
            agent_id: "codex".into(),
            acp_session_id: Some("acp-p".into()),
            fork_parent: Some(ForkParent {
                session_id: "sid-gp".into(),
                cutoff_seq: 5,
                acp_session_id: Some("acp-gp".into()),
                session_name: Some("Grandparent".into()),
            }),
            explicitly_killed: true,
            history_epoch: "ep-p".into(),
            next_seq: 9,
            history: p_events.clone(),
            ..Default::default()
        },
    )
    .unwrap();

    // Child C forked from P at cutoff_seq=8: own seq 9..=11 (zero copy of P or G).
    let c_events: Vec<AcpWireEvent> = vec![
        AcpWireEvent::new(9, json!({"type": "system_notice", "kind": "session_forked", "parent_session_id": "sid-p", "parent_name": "Parent", "cutoff_seq": 8, "text": "Branched from \"Parent\"."})),
        AcpWireEvent::new(10, json!({"type": "user_message", "turn_id": "t-1", "text": "c q1"})),
        AcpWireEvent::new(11, json!({"type": "agent_message_chunk", "turn_id": "t-1", "text": "c a1"})),
    ];
    write_archive("sid-c", &c_events);
    AcpSession::write_record_to_disk(
        dir.path(),
        "sid-c",
        &PersistedAcpSession {
            v: 2,
            id: "sid-c".into(),
            name: "Child".into(),
            agent_id: "codex".into(),
            acp_session_id: Some("acp-c".into()),
            fork_parent: Some(ForkParent {
                session_id: "sid-p".into(),
                cutoff_seq: 8,
                acp_session_id: Some("acp-p".into()),
                session_name: Some("Parent".into()),
            }),
            explicitly_killed: true,
            history_epoch: "ep-c".into(),
            next_seq: 12,
            history: c_events.clone(),
            ..Default::default()
        },
    )
    .unwrap();

    let mgr = AcpManager::new_with_store_dir(dir.path().to_owned());
    let child = mgr.get_session("sid-c").unwrap();
    {
        let st = child.state.lock().unwrap();
        assert_eq!(st.history_floor(), 1);
        assert_eq!(st.restored_history.as_ref().unwrap().first, 1);
    }

    // Initial paged snapshot replays only C's own events (9..=11) with history_floor=1.
    let (tx, mut rx) = mpsc::channel(16);
    child.subscribe_and_replay_with_epoch(tx.clone(), 0, None, 20, false, None);
    let snap = recv_through(&mut rx, "snapshot_end").await;
    assert_eq!(snap[0]["event"]["history_floor"], 1);
    assert_eq!(snap[0]["event"]["first_seq"], 9);
    assert_eq!(snap[0]["event"]["latest_seq"], 11);
    let epoch = snap[0]["event"]["history_epoch"].as_str().unwrap().to_owned();
    let own_seqs: Vec<u64> = snap
        .iter()
        .filter_map(|e| e["seq"].as_u64().filter(|&s| s > 0))
        .collect();
    assert_eq!(own_seqs, vec![9, 10, 11]);

    // Page 1 across P + G boundary: before_seq=9, limit=5 -> contiguous 4..=8.
    mgr.dispatch_input(
        "sid-c".into(),
        json!({"op": "history_page", "history_epoch": epoch, "before_seq": 9, "limit": 5, "request_id": "p1"}).to_string(),
        tx.clone(),
    );
    let p1 = recv_event(&mut rx).await;
    assert_eq!(p1["event"]["history_floor"], 1);
    let p1_seqs: Vec<u64> = p1["event"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(p1_seqs, vec![4, 5, 6, 7, 8]);

    // Page 2 from G: before_seq=4, limit=5 -> contiguous 1..=3.
    mgr.dispatch_input(
        "sid-c".into(),
        json!({"op": "history_page", "history_epoch": epoch, "before_seq": 4, "limit": 5, "request_id": "p2"}).to_string(),
        tx.clone(),
    );
    let p2 = recv_event(&mut rx).await;
    let p2_seqs: Vec<u64> = p2["event"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(p2_seqs, vec![1, 2, 3]);

    // Detail lookup for deferred tool_call at seq=3 in G succeeds seamlessly.
    mgr.dispatch_input(
        "sid-c".into(),
        json!({"op": "history_detail", "history_epoch": epoch, "seqs": [3], "request_id": "d1"}).to_string(),
        tx.clone(),
    );
    let d1 = recv_event(&mut rx).await;
    assert_eq!(d1["event"]["type"], "history_detail");
    assert_eq!(d1["event"]["events"][0]["seq"], 3);
    assert_eq!(
        d1["event"]["events"][0]["event"]["raw_output"],
        "secret-gp-tool-payload"
    );

    // Deleting grandparent archive degrades floor cleanly to P's start (6) with no errors.
    std::fs::remove_file(crate::acp::history_archive::persisted_history_archive_path(
        dir.path(),
        "sid-gp",
    ))
    .unwrap();
    assert_eq!(child.state.lock().unwrap().history_floor(), 6);
    mgr.dispatch_input(
        "sid-c".into(),
        json!({"op": "history_page", "history_epoch": epoch, "before_seq": 6, "limit": 5, "request_id": "p3"}).to_string(),
        tx.clone(),
    );
    let p3 = recv_event(&mut rx).await;
    assert_eq!(p3["event"]["history_floor"], 6);
    assert!(p3["event"]["events"].as_array().unwrap().is_empty());
    assert!(p3["event"].get("error").is_none());

    // Deleting parent archive degrades floor cleanly to C's own start (9).
    std::fs::remove_file(crate::acp::history_archive::persisted_history_archive_path(
        dir.path(),
        "sid-p",
    ))
    .unwrap();
    assert_eq!(child.state.lock().unwrap().history_floor(), 9);
}

#[cfg(unix)]
#[tokio::test]
async fn create_session_fork_links_local_parent_without_copying_history() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("acp-sessions");
    std::fs::create_dir_all(&store_dir).unwrap();

    // Seed a local persisted OMT parent session with 4 historical events.
    let parent_events = vec![
        AcpWireEvent::new(1, json!({"type": "agent_status", "state": "starting"})),
        AcpWireEvent::new(2, json!({"type": "user_message", "turn_id": "t-1", "text": "parent prompt"})),
        AcpWireEvent::new(3, json!({"type": "agent_message_chunk", "turn_id": "t-1", "text": "parent answer"})),
        AcpWireEvent::new(4, json!({"type": "agent_status", "state": "idle"})),
    ];
    let mut parent_archive = crate::acp::history_archive::AcpHistoryArchive::create_fresh(
        crate::acp::history_archive::persisted_history_archive_path(&store_dir, "omt-parent"),
    );
    for ev in &parent_events {
        parent_archive.append_encoded(ev.seq, &ev.encode());
    }
    AcpSession::write_record_to_disk(
        &store_dir,
        "omt-parent",
        &PersistedAcpSession {
            v: 2,
            id: "omt-parent".into(),
            name: "Main Thread".into(),
            agent_id: "codex".into(),
            agent_name: "Codex".into(),
            cwd: dir.path().to_string_lossy().into_owned(),
            acp_session_id: Some("acp-parent-1".into()),
            explicitly_killed: true,
            history_epoch: "ep-parent".into(),
            next_seq: 5,
            history: parent_events,
            ..Default::default()
        },
    )
    .unwrap();

    // Minimal mock agent that handles initialize + session/fork.
    let script_path = dir.path().join("mock-fork-agent.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*|*'"method": "initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentInfo":{"name":"Codex","version":"1.0"},"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"fork":{}}}}}\n' "$id"
      ;;
    *'"method":"session/fork"'*|*'"method": "session/fork"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"acp-fork-1"}}\n' "$id"
      ;;
  esac
done
"#;
    std::fs::write(&script_path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mgr = Arc::new(AcpManager::new_with_store_dir(store_dir.clone()));
    let desc = AcpAgentDescriptor {
        id: "codex".into(),
        name: "Codex".into(),
        command: script_path.to_string_lossy().into_owned(),
        args: Vec::new(),
        env: HashMap::new(),
        available: true,
        install_hint: String::new(),
        source: "builtin".into(),
    };
    let (tx, mut rx) = mpsc::channel(64);
    let (child, created) = mgr
        .create_session_with_descriptor_checked(
            "omt-child".into(),
            "Forked Thread".into(),
            dir.path().to_string_lossy().into_owned(),
            desc,
            String::new(),
            AcpPermissionMode::Ask,
            None,
            Some(("acp-parent-1".into(), true)),
            HashMap::new(),
            Some((tx.clone(), 20)),
            0,
            0,
        )
        .await
        .unwrap();
    assert!(created);

    // Wait for session_ready on the forked child.
    let mut ready_seen = false;
    let mut fork_notice_seen = false;
    for _ in 0..32 {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for forked child ready")
            .expect("viewer channel closed");
        let parsed = decode_event(&ev);
        if parsed["event"]["type"] == "system_notice"
            && parsed["event"]["kind"] == "session_forked"
        {
            fork_notice_seen = true;
            assert_eq!(parsed["event"]["parent_session_id"], "omt-parent");
            assert_eq!(parsed["event"]["parent_name"], "Main Thread");
            assert_eq!(parsed["event"]["cutoff_seq"], 4);
        }
        if parsed["event"]["type"] == "session_ready" {
            ready_seen = true;
            break;
        }
    }
    assert!(ready_seen, "child must emit session_ready");
    assert!(fork_notice_seen, "child must emit session_forked boundary notice");

    let (epoch, own_floor) = {
        let st = child.state.lock().unwrap();
        assert_eq!(st.history_floor(), 1);
        assert_eq!(st.fork_parent.as_ref().unwrap().session_id, "omt-parent");
        assert_eq!(st.fork_parent.as_ref().unwrap().cutoff_seq, 4);
        let child_archive_floor = st.history_archive.as_ref().unwrap().floor().unwrap();
        assert_eq!(child_archive_floor, 5, "child archive must start at cutoff+1 without copying parent");
        (st.history_epoch.clone(), child_archive_floor)
    };

    // Paging upward from child's own floor transparently fetches parent's seq 1..=4.
    mgr.dispatch_input(
        "omt-child".into(),
        json!({"op": "history_page", "history_epoch": epoch, "before_seq": own_floor, "limit": 10, "request_id": "fork-p1"}).to_string(),
        tx.clone(),
    );
    let mut page_reply = None;
    for _ in 0..16 {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let parsed = decode_event(&ev);
        if parsed["event"]["type"] == "history_page" && parsed["event"]["request_id"] == "fork-p1" {
            page_reply = Some(parsed);
            break;
        }
    }
    let page = page_reply.expect("history_page reply");
    let seqs: Vec<u64> = page["event"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4]);
    assert_eq!(page["event"]["events"][1]["event"]["text"], "parent prompt");

    child.kill().await;
}
