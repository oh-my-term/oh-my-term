use super::*;
use std::sync::atomic::AtomicU16;

const SUB_TERM_MAX_SNAPSHOT_BYTES: usize = 128 * 1024;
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

/// Inspect live non-zombie descendant processes of `shell_pid` so closing the
/// companion terminal can warn the user before killing active jobs.
#[cfg(target_os = "linux")]
pub(in crate::acp) fn list_sub_term_child_processes(shell_pid: u32) -> Vec<String> {
    if shell_pid == 0 {
        return Vec::new();
    }
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut children_by_ppid: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(open) = stat.find('(') else {
            continue;
        };
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        if close <= open {
            continue;
        }
        let comm = stat[open + 1..close].trim().to_string();
        let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        // Fields after ')': 0=state, 1=ppid
        let state = rest.first().copied().unwrap_or("");
        if state == "Z" || state == "X" {
            continue;
        }
        let Some(ppid) = rest.get(1).and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        children_by_ppid.entry(ppid).or_default().push((pid, comm));
    }
    collect_descendant_names(shell_pid, &children_by_ppid)
}

#[cfg(target_os = "macos")]
pub(in crate::acp) fn list_sub_term_child_processes(shell_pid: u32) -> Vec<String> {
    if shell_pid == 0 {
        return Vec::new();
    }
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,stat=,comm="])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut children_by_ppid: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Some(ppid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Some(stat) = parts.next() else {
            continue;
        };
        if stat.starts_with('Z') {
            continue;
        }
        let comm_full = parts.collect::<Vec<_>>().join(" ");
        let comm = Path::new(comm_full.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(comm_full.trim())
            .to_string();
        if !comm.is_empty() {
            children_by_ppid.entry(ppid).or_default().push((pid, comm));
        }
    }
    collect_descendant_names(shell_pid, &children_by_ppid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(in crate::acp) fn list_sub_term_child_processes(_shell_pid: u32) -> Vec<String> {
    Vec::new()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn collect_descendant_names(
    root_pid: u32,
    children_by_ppid: &HashMap<u32, Vec<(u32, String)>>,
) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen_pids = std::collections::HashSet::new();
    let mut queue = VecDeque::new();
    seen_pids.insert(root_pid);
    queue.push_back(root_pid);
    while let Some(cur) = queue.pop_front() {
        if let Some(kids) = children_by_ppid.get(&cur) {
            for (kid_pid, comm) in kids {
                if !seen_pids.insert(*kid_pid) {
                    continue;
                }
                if !comm.is_empty() && !names.contains(comm) && names.len() < 8 {
                    names.push(comm.clone());
                }
                queue.push_back(*kid_pid);
            }
        }
    }
    names
}

pub(in crate::acp) struct AcpSubTerm {
    pty: Arc<omtc_lib::pty::PtySession>,
    cwd: String,
    cols: AtomicU16,
    rows: AtomicU16,
    exited: AtomicBool,
    closed: AtomicBool,
}

impl AcpSubTerm {
    fn clamp_dims(cols: u16, rows: u16) -> (u16, u16) {
        let c = if cols == 0 { 80 } else { cols.clamp(20, 400) };
        let r = if rows == 0 { 24 } else { rows.clamp(6, 200) };
        (c, r)
    }

    fn current_dims(&self) -> (u16, u16) {
        let (vc, vr) = self.pty.size();
        if vc > 0 && vr > 0 {
            (vc, vr)
        } else {
            (
                self.cols.load(Ordering::Relaxed),
                self.rows.load(Ordering::Relaxed),
            )
        }
    }

    fn snapshot_vt(&self) -> Vec<u8> {
        self.pty.snapshot(
            SUB_TERM_MAX_SNAPSHOT_BYTES,
            omtc_lib::config::SnapshotStyleMode::Full,
        )
    }

    pub(in crate::acp) fn shutdown(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.exited.store(true, Ordering::Release);
        // Close the PTY master fd BEFORE kill(): interactive shells (zsh/bash)
        // ignore SIGTERM, so closing the master delivers SIGHUP immediately and
        // lets the shell exit cleanly in milliseconds instead of waiting for
        // PtySession::kill()'s 2-second SIGTERM -> SIGKILL timeout.
        self.pty.close();
        #[cfg(unix)]
        {
            let pid = self.pty.pid() as i32;
            if pid > 0 {
                unsafe {
                    libc::kill(-pid, libc::SIGHUP);
                }
            }
        }
        self.pty.kill();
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

    pub(in crate::acp) fn take_sub_term(&self) -> Option<Arc<AcpSubTerm>> {
        self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(in crate::acp) fn close_sub_term(&self) {
        if let Some(sub) = self.take_sub_term() {
            sub.shutdown();
        }
    }

    async fn send_sub_term_event(
        &self,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
        event: Value,
    ) {
        let wire = AcpWireEvent::new(0, event);
        let msg = TerminalMessage {
            msg_type: "output".into(),
            session_id: self.id.clone(),
            data: BASE64.encode(wire.encode()),
            ..Default::default()
        };
        let _ = viewer_tx.send(msg).await;
    }

    pub(in crate::acp) async fn handle_sub_term_open(
        self: &Arc<Self>,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
        cols: u16,
        rows: u16,
        cwd: Option<String>,
        restart: bool,
        sender_id: String,
    ) {
        let (c, r) = AcpSubTerm::clamp_dims(cols, rows);

        if !restart {
            let existing = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(sub) = existing
                && !sub.closed.load(Ordering::Acquire)
                && !sub.exited.load(Ordering::Acquire)
                && sub.pty.is_running()
            {
                let (cur_c, cur_r) = sub.current_dims();
                let mut resized_to = None;
                if (cols > 0 || rows > 0) && (c != cur_c || r != cur_r) {
                    if let Ok((nc, nr)) = sub.pty.resize(c, r) {
                        sub.cols.store(nc, Ordering::Relaxed);
                        sub.rows.store(nr, Ordering::Relaxed);
                        resized_to = Some((nc, nr));
                    }
                }
                let snapshot = sub.snapshot_vt();
                let (actual_c, actual_r) = sub.current_dims();
                self.send_sub_term_event(
                    viewer_tx,
                    json!({
                        "type": "sub_term_ready",
                        "cwd": sub.cwd,
                        "cols": actual_c,
                        "rows": actual_r,
                        "replay_b64": BASE64.encode(&snapshot),
                        "snapshot": true,
                        "reused": true,
                        "sender_id": sender_id,
                    }),
                )
                .await;
                if let Some((nc, nr)) = resized_to {
                    self.broadcast_ephemeral_event(json!({
                        "type": "sub_term_resized",
                        "cols": nc,
                        "rows": nr,
                        "sender_id": sender_id,
                    }));
                }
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
        #[cfg(unix)]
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
                self.send_sub_term_event(
                    viewer_tx,
                    json!({
                        "type": "sub_term_error",
                        "message": format!("Failed to start companion terminal: {err}"),
                    }),
                )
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
        });
        {
            let mut slot = self.sub_term.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = slot.replace(sub.clone()) {
                prev.shutdown();
            }
        }

        self.send_sub_term_event(
            viewer_tx,
            json!({
                "type": "sub_term_ready",
                "cwd": target_cwd,
                "cols": c,
                "rows": r,
                "replay_b64": "",
                "snapshot": false,
                "reused": false,
                "sender_id": sender_id,
            }),
        )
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
                            // Feed PtySession's VT100 parser so snapshots reflect the
                            // true rendered screen rather than mismatched raw bytes.
                            reader_sub.pty.append_output(chunk);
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

    pub(in crate::acp) fn handle_sub_term_resize(&self, cols: u16, rows: u16, sender_id: String) {
        let (c, r) = AcpSubTerm::clamp_dims(cols, rows);
        let sub = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sub) = sub
            && !sub.closed.load(Ordering::Acquire)
            && !sub.exited.load(Ordering::Acquire)
        {
            let (cur_c, cur_r) = sub.current_dims();
            if c == cur_c && r == cur_r {
                return;
            }
            if let Ok((nc, nr)) = sub.pty.resize(c, r) {
                sub.cols.store(nc, Ordering::Relaxed);
                sub.rows.store(nr, Ordering::Relaxed);
                self.broadcast_ephemeral_event(json!({
                    "type": "sub_term_resized",
                    "cols": nc,
                    "rows": nr,
                    "sender_id": sender_id,
                }));
            }
        }
    }

    pub(in crate::acp) async fn handle_sub_term_close(
        &self,
        viewer_tx: &mpsc::Sender<TerminalMessage>,
        force: bool,
    ) {
        if !force {
            let existing = self.sub_term.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(sub) = existing
                && !sub.closed.load(Ordering::Acquire)
                && !sub.exited.load(Ordering::Acquire)
                && sub.pty.is_running()
            {
                let children = list_sub_term_child_processes(sub.pty.pid());
                if !children.is_empty() {
                    self.send_sub_term_event(
                        viewer_tx,
                        json!({
                            "type": "sub_term_close_confirm",
                            "children": children,
                        }),
                    )
                    .await;
                    return;
                }
            }
        }
        let taken = self.take_sub_term();
        let closed_ev = json!({ "type": "sub_term_closed" });
        // Notify the requesting viewer reliably AND broadcast to other windows
        // immediately, then tear down the PTY on a blocking thread so closing
        // never stalls the UI or Tokio worker thread.
        self.send_sub_term_event(viewer_tx, closed_ev.clone()).await;
        self.broadcast_ephemeral_event(closed_ev);
        if let Some(sub) = taken {
            tokio::task::spawn_blocking(move || sub.shutdown());
        }
    }
}
