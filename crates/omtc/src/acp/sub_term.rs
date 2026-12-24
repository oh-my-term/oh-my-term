use super::*;
use std::sync::atomic::AtomicU16;

const SUB_TERM_MAX_REPLAY_BYTES: usize = 128 * 1024;
const SUB_TERM_MAX_INPUT_BYTES: usize = 64 * 1024;

fn default_companion_shell() -> (String, Vec<String>) {
    #[cfg(unix)]
    {
        if let Ok(sh) = std::env::var("SHELL") {
            let trimmed = sh.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                return (trimmed.to_string(), Vec::new());
            }
        }
        for candidate in ["/bin/zsh", "/bin/bash", "/usr/bin/bash", "/bin/sh"] {
            if Path::new(candidate).is_file() {
                return (candidate.to_string(), Vec::new());
            }
        }
        ("/bin/sh".to_string(), Vec::new())
    }
    #[cfg(windows)]
    {
        if let Ok(comspec) = std::env::var("COMSPEC") {
            let trimmed = comspec.trim();
            if !trimmed.is_empty() {
                return (trimmed.to_string(), Vec::new());
            }
        }
        ("cmd.exe".to_string(), Vec::new())
    }
}

pub(in crate::acp) struct AcpSubTerm {
    pty: Arc<omtc_lib::pty::PtySession>,
    cwd: String,
    cols: AtomicU16,
    rows: AtomicU16,
    exited: AtomicBool,
    closed: AtomicBool,
    replay: StdMutex<VecDeque<u8>>,
}

impl AcpSubTerm {
    fn clamp_dims(cols: u16, rows: u16) -> (u16, u16) {
        let c = if cols == 0 { 80 } else { cols.clamp(20, 400) };
        let r = if rows == 0 { 24 } else { rows.clamp(6, 200) };
        (c, r)
    }

    fn append_replay(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut buf = self.replay.lock().unwrap_or_else(|e| e.into_inner());
        if chunk.len() >= SUB_TERM_MAX_REPLAY_BYTES {
            buf.clear();
            buf.extend(&chunk[chunk.len() - SUB_TERM_MAX_REPLAY_BYTES..]);
            return;
        }
        let overflow = (buf.len() + chunk.len()).saturating_sub(SUB_TERM_MAX_REPLAY_BYTES);
        if overflow > 0 {
            buf.drain(..overflow);
        }
        buf.extend(chunk);
    }

    fn snapshot_replay(&self) -> Vec<u8> {
        let buf = self.replay.lock().unwrap_or_else(|e| e.into_inner());
        buf.iter().copied().collect()
    }

    pub(in crate::acp) fn shutdown(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.exited.store(true, Ordering::Release);
        self.pty.kill();
        self.pty.close();
    }
}

impl Drop for AcpSubTerm {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl AcpSession {
    pub(in crate::acp) fn broadcast_ephemeral_event(&self, event: Value) {
        let wire = AcpWireEvent::new(0, event);
        let bytes = Arc::new(wire.encode());
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &st.subscribers {
            let _ = entry.sub_tx.try_send(bytes.clone());
        }
    }

    pub(in crate::acp) fn close_sub_term(&self) {
        let existing = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(sub) = existing {
            sub.shutdown();
        }
    }

    pub(in crate::acp) async fn handle_sub_term_open(
        self: &Arc<Self>,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
        cols: u16,
        rows: u16,
        cwd: Option<String>,
        restart: bool,
    ) {
        let (c, r) = AcpSubTerm::clamp_dims(cols, rows);
        let send_to_viewer = |ev: Value| {
            let wire = AcpWireEvent::new(0, ev);
            let msg = TerminalMessage {
                msg_type: "output".into(),
                session_id: self.id.clone(),
                data: BASE64.encode(wire.encode()),
                ..Default::default()
            };
            async move {
                let _ = viewer_tx.send(msg).await;
            }
        };

        if !restart {
            let existing = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(sub) = existing
                && !sub.closed.load(Ordering::Acquire)
                && !sub.exited.load(Ordering::Acquire)
                && sub.pty.is_running()
            {
                let (cur_c, cur_r) = (
                    sub.cols.load(Ordering::Relaxed),
                    sub.rows.load(Ordering::Relaxed),
                );
                if (cols > 0 || rows > 0) && (c != cur_c || r != cur_r) {
                    if let Ok((nc, nr)) = sub.pty.resize(c, r) {
                        sub.cols.store(nc, Ordering::Relaxed);
                        sub.rows.store(nr, Ordering::Relaxed);
                    }
                }
                let replay = sub.snapshot_replay();
                send_to_viewer(json!({
                    "type": "sub_term_ready",
                    "cwd": sub.cwd,
                    "cols": sub.cols.load(Ordering::Relaxed),
                    "rows": sub.rows.load(Ordering::Relaxed),
                    "replay_b64": BASE64.encode(&replay),
                    "reused": true,
                }))
                .await;
                return;
            }
        }

        // Replace any exited or restarted companion terminal.
        self.close_sub_term();

        let target_cwd = cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && Path::new(s).is_dir())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let current = self.current_cwd();
                if !current.is_empty() && Path::new(&current).is_dir() {
                    current
                } else {
                    std::env::home_dir()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| ".".to_string())
                }
            });

        let mut env = HashMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("OMT_COMPANION_TERM".into(), "1".into());
        if let Some(loc) = omtc_lib::pty::utf8_locale_override() {
            env.insert("LANG".into(), loc.into());
        }

        let (shell_cmd, shell_args) = default_companion_shell();
        let pty_id = format!("subterm:{}", self.id);
        let pty = match omtc_lib::pty::start_pty(
            &pty_id,
            &shell_cmd,
            &shell_args,
            &target_cwd,
            &env,
            c,
            r,
        ) {
            Ok(p) => Arc::new(p),
            Err(err) => {
                send_to_viewer(json!({
                    "type": "sub_term_error",
                    "message": format!("Failed to start companion terminal: {err}"),
                }))
                .await;
                return;
            }
        };

        let sub = Arc::new(AcpSubTerm {
            pty: pty.clone(),
            cwd: target_cwd.clone(),
            cols: AtomicU16::new(c),
            rows: AtomicU16::new(r),
            exited: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            replay: StdMutex::new(VecDeque::new()),
        });
        {
            let mut slot = self.sub_term.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = slot.replace(sub.clone()) {
                prev.shutdown();
            }
        }

        send_to_viewer(json!({
            "type": "sub_term_ready",
            "cwd": target_cwd,
            "cols": c,
            "rows": r,
            "replay_b64": "",
            "reused": false,
        }))
        .await;

        let session = self.clone();
        let reader_sub = sub.clone();
        let _ = std::thread::Builder::new()
            .name("acp-subterm-read".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader_sub.pty.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if reader_sub.closed.load(Ordering::Acquire) {
                                break;
                            }
                            let chunk = &buf[..n];
                            reader_sub.append_replay(chunk);
                            session.broadcast_ephemeral_event(json!({
                                "type": "sub_term_output",
                                "data_b64": BASE64.encode(chunk),
                            }));
                        }
                        Err(_) => break,
                    }
                }
                let code = reader_sub.pty.wait();
                reader_sub.exited.store(true, Ordering::Release);
                if !reader_sub.closed.load(Ordering::Acquire) {
                    session.broadcast_ephemeral_event(json!({
                        "type": "sub_term_exited",
                        "code": code,
                    }));
                }
            });
    }

    pub(in crate::acp) fn handle_sub_term_input(&self, data: String, data_b64: String) {
        let bytes = if !data_b64.is_empty() {
            let Ok(decoded) = BASE64.decode(data_b64.as_bytes()) else {
                return;
            };
            decoded
        } else {
            data.into_bytes()
        };
        if bytes.is_empty() || bytes.len() > SUB_TERM_MAX_INPUT_BYTES {
            return;
        }
        let sub = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sub) = sub
            && !sub.closed.load(Ordering::Acquire)
            && !sub.exited.load(Ordering::Acquire)
        {
            let _ = sub.pty.write_input(&bytes);
        }
    }

    pub(in crate::acp) fn handle_sub_term_resize(&self, cols: u16, rows: u16) {
        let (c, r) = AcpSubTerm::clamp_dims(cols, rows);
        let sub = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sub) = sub
            && !sub.closed.load(Ordering::Acquire)
            && !sub.exited.load(Ordering::Acquire)
            && let Ok((nc, nr)) = sub.pty.resize(c, r)
        {
            sub.cols.store(nc, Ordering::Relaxed);
            sub.rows.store(nr, Ordering::Relaxed);
        }
    }

    pub(in crate::acp) fn handle_sub_term_close(&self) {
        self.close_sub_term();
        self.broadcast_ephemeral_event(json!({
            "type": "sub_term_closed",
        }));
    }
}
