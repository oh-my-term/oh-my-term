use super::*;

mod background;
mod lifecycle;
mod history;
mod providers;
mod queue;
mod resume;
mod turns;

fn decode_event(msg: &TerminalMessage) -> Value {
    let bytes = BASE64.decode(&msg.data).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn python_agent(id: &str, name: &str, script: &std::path::Path) -> AcpAgentDescriptor {
    #[cfg(windows)]
    let python = "python";
    #[cfg(not(windows))]
    let python = ["/usr/bin/python3", "/opt/homebrew/bin/python3", "/usr/local/bin/python3"]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .unwrap_or("python3");
    AcpAgentDescriptor {
        id: id.into(),
        name: name.into(),
        command: python.into(),
        args: vec![script.to_string_lossy().into_owned()],
        // ACP JSON lines use UTF-8 even when the Windows console uses a local code page.
        env: HashMap::from([("PYTHONIOENCODING".into(), "utf-8".into())]),
        available: true,
        source: "custom".into(),
        install_hint: String::new(),
    }
}

#[cfg(unix)]
async fn recv_lifecycle_through(
    session: &AcpSession,
    rx: &mut mpsc::Receiver<TerminalMessage>,
    expected: &str,
    matches: impl Fn(&Value) -> bool,
) -> Vec<Value> {
    let mut events = Vec::new();
    let received = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(message) = rx.recv().await {
            let event = decode_event(&message);
            let end = matches(&event["event"]);
            events.push(event);
            if end {
                return true;
            }
        }
        false
    }).await;
    if received != Ok(true) {
        let types: Vec<_> = events.iter().filter_map(|event| event["event"]["type"].as_str()).collect();
        let st = session.state.lock().unwrap_or_else(|e| e.into_inner());
        panic!(
            "waiting for {expected}: {received:?}; saw {types:?}; state={}, running={}, pid={}, generation={}, exit_code={:?}",
            st.agent_state, st.running, st.pid, st.child_gen, st.exit_code,
        );
    }
    events
}

async fn recv_through(rx: &mut mpsc::Receiver<TerminalMessage>, kind: &str) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let event = recv_event(rx).await;
        let end = event["event"]["type"] == kind;
        events.push(event);
        if end {
            return events;
        }
    }
}

async fn recv_event(rx: &mut mpsc::Receiver<TerminalMessage>) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for ACP event")
        .expect("ACP pump closed");
    decode_event(&message)
}

#[cfg(unix)]
async fn wait_for_wake_event(
    rx: &mut mpsc::Receiver<TerminalMessage>,
    case: &str,
    name: &str,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = rx.recv().await {
            let ev = decode_event(&msg);
            if matches(&ev["event"]) {
                return ev["event"].clone();
            }
        }
        panic!("{case}: event stream closed while waiting for {name}");
    })
    .await
    .unwrap_or_else(|_| panic!("{case}: timed out waiting for {name}"))
}

async fn spawn_test_acp_ready(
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

async fn wait_test_acp_idle(sess: &Arc<AcpSession>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if sess.state.lock().unwrap().agent_state == "idle" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
