use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Viewer = mpsc::Sender<TerminalMessage>;

pub(super) struct Request {
    viewer: Viewer,
    resume_key: String,
    action: String,
    reply: String,
}

pub(super) fn login_command(agent: &str) -> Option<(&'static str, &'static [&'static str])> {
    match agent {
        "codex" => Some(("codex", &["login", "--device-auth"])),
        "claude" => Some(("claude", &["auth", "login"])),
        "antigravity" => Some(("agy", &["acp", "--login"])),
        "pi" => Some(("pi-acp", &["--terminal-login"])),
        "opencode" => Some(("opencode", &["auth", "login"])),
        "qoder" => Some(("qodercli", &["login"])),
        _ => None,
    }
}

fn configure_login_path(command: &mut Command, bin: &str, cwd: &Path, path: &std::ffi::OsStr) {
    command.env("PATH", path);
    if bin == "pi-acp" {
        // OpenMA resolves project dependencies relative to the process directory.
        command.current_dir(cwd);
        crate::acp_registry::configure_pi_sdk(command.as_std_mut(), cwd);
    }
}

#[cfg(all(test, unix))]
#[test]
fn pi_login_uses_global_sdk_unless_project_has_one() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let package = "node_modules/@earendil-works/pi-coding-agent";
    let sdk = root.path().join("lib").join(package);
    let cli = sdk.join("dist/bundle/cli.js");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(sdk.join("package.json"), "{}").unwrap();
    std::fs::write(&cli, "").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&cli, root.path().join("pi")).unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let login = || {
        let mut command = Command::new("openma-pi-acp");
        configure_login_path(&mut command, login_command("pi").unwrap().0, &cwd, root.path().as_os_str());
        assert_eq!(command.as_std().get_current_dir(), Some(cwd.as_path()));
        command.as_std().get_envs()
            .find(|(k, _)| *k == "PI_ACP_PI_PACKAGE_DIR")
            .and_then(|(_, v)| v.map(PathBuf::from))
    };
    if std::env::var_os("PI_ACP_PI_PACKAGE_DIR").is_none() {
        assert_eq!(login(), Some(sdk.canonicalize().unwrap()));
    }
    let local = cwd.join(package);
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("package.json"), "{}").unwrap();
    assert_eq!(login(), None);
}

// Login messages must never reach the session transcript, snapshots or other viewers.
async fn send(viewer: &Viewer, sid: &str, state: &str, text: &str) -> Result<(), ()> {
    let wire = AcpWireEvent::new(0, json!({"type":"agent_login","state":state,"text":text}));
    viewer
        .send(TerminalMessage {
            msg_type: "output".into(),
            session_id: sid.into(),
            data: BASE64.encode(wire.encode()),
            ..Default::default()
        })
        .await
        .map_err(|_| ())
}

async fn interact(
    mut child: Child,
    opencode: bool,
    sid: &str,
    viewer: &mut Viewer,
    resume_key: &str,
    rx: &mut mpsc::Receiver<Request>,
) -> Result<bool, ()> {
    let mut out = child.stdout.take().ok_or(())?;
    let mut err = child.stderr.take().ok_or(())?;
    let mut input = child.stdin.take().ok_or(())?;
    let (mut a, mut b) = ([0; 2048], [0; 2048]);
    let (mut stdout, mut stderr) = (true, true);
    let mut total = 0;
    let resumable = resume_key.len() == 64 && resume_key.bytes().all(|c| c.is_ascii_hexdigit());
    let mut output = String::new();
    loop {
        let bytes = tokio::select! {
            _ = viewer.closed(), if !resumable => return Ok(false),
            req = rx.recv() => {
                let Some(req) = req else { return Ok(false) };
                if req.action == "resume" && resumable && req.resume_key == resume_key {
                    *viewer = req.viewer;
                    let _ = send(viewer, sid, "resumed", &output).await;
                    continue;
                }
                if !viewer.same_channel(&req.viewer) || matches!(req.action.as_str(), "start" | "resume" | "retry") {
                    let _ = send(&req.viewer,sid,"busy","").await;
                    continue;
                }
                if req.action == "cancel" {return Ok(false)}
                if opencode && req.action == "choose" {
                    if let Ok(index @ 0..=32) = req.reply.parse::<usize>() {
                        output.clear();
                        for _ in 0..index {
                            input.write_all(b"\x1b[B").await.map_err(|_| ())?;
                        }
                        input.write_all(b"\r").await.map_err(|_| ())?;
                    }
                    continue;
                }
                if req.action=="reply" && req.reply.len() <= 4096 && !req.reply.contains(['\r','\n','\0']) {
                    output.clear();
                    input.write_all(req.reply.as_bytes()).await.map_err(|_| ())?;
                    input.write_all(if opencode { b"\r" } else { b"\n" }).await.map_err(|_| ())?;
                }
                continue;
            }
            n = out.read(&mut a), if stdout => {
                let n=n.map_err(|_| ())?;
                stdout=n>0;
                &a[..n]
            }
            n = err.read(&mut b), if stderr => {
                let n=n.map_err(|_| ())?;
                stderr=n>0;
                &b[..n]
            }
            status = child.wait(), if !stdout && !stderr => return status.map_err(|_| ())?.success().then_some(true).ok_or(()),
        };
        if bytes.is_empty() {
            continue;
        }
        total += bytes.len();
        if total > 65536 {
            return Err(());
        }
        let text = String::from_utf8_lossy(bytes);
        if resumable {
            output.push_str(&text);
        }
        if send(viewer, sid, "output", &text).await.is_err() && !resumable {
            return Err(());
        }
    }
}

impl AcpSession {
    pub(super) async fn login_request(
        self: &Arc<Self>,
        viewer: &Viewer,
        action: String,
        reply: String,
        resume_key: String,
    ) {
        let req = Request {
            viewer: viewer.clone(),
            resume_key,
            action,
            reply,
        };
        let pending = self.login.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(tx) = pending {
            if tx.try_send(req).is_ok() {
                return;
            }
        } else if login_command(&self.agent_id).is_some()
            && (req.action == "start"
                || (self.agent_id == "claude" && req.action == "retry"))
        {
            let target = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let provider_ok = st.provider_id.is_none() || self.agent_id == "qoder";
                let idle_ok = matches!(st.agent_state.as_str(), "idle" | "sleeping")
                    && !st.provider_switching
                    && !st.turn_active
                    && !st.resuming
                    && provider_ok
                    && st.queued_prompts.is_empty();
                if idle_ok {
                    match st.acp_session_id.clone() {
                        Some(id) if st.supports_load_session => {
                            // Pi announces a session ID and a welcome message before
                            // it has a session file. Only a complete, turn-free
                            // history is safe to reopen with session/new.
                            let fresh_pi = self.agent_id == "pi"
                                && st.history.front().is_some_and(|(ev, _)| ev.seq == 1)
                                && !st.history.iter().any(|(ev, _)| {
                                    ev.event["type"] == "user_message"
                                        || ev.event["type"] == "turn_done"
                                        || ev.event["turn_id"]
                                            .as_str()
                                            .is_some_and(|id| !id.is_empty())
                                });
                            Some((st.child_gen, (!fresh_pi).then_some((id, false))))
                        }
                        None => Some((st.child_gen, None)),
                        _ => None,
                    }
                } else {
                    None
                }
            };
            if let Some((generation, resume)) = target {
                if self
                    .login_flow("", generation, resume, Some(req))
                    .await
                {
                    self.set_agent_state("idle");
                    self.drain_next_queued_prompt();
                }
                return;
            }
        }
        let _ = send(viewer, &self.id, "unavailable", "").await;
    }

    pub(super) async fn await_login(
        self: &Arc<Self>,
        issue: &str,
        expected_gen: u64,
        resume: Option<(String, bool)>,
    ) -> bool {
        self.login_flow(issue, expected_gen, resume, None).await
    }

    async fn login_flow(
        self: &Arc<Self>,
        issue: &str,
        mut expected_gen: u64,
        resume: Option<(String, bool)>,
        initial: Option<Request>,
    ) -> bool {
        let manual = initial.is_some();
        let Some((bin, args)) = login_command(&self.agent_id) else {
            return false;
        };
        let loading_history = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .acp_session_id
            .is_none()
            && resume.is_some();
        let (tx, mut rx) = mpsc::channel::<Request>(8);
        let cwd = self.current_cwd();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.child_gen != expected_gen || st.explicit_kill || !st.running || st.turn_active {
                return false;
            }
            let mut login = self.login.lock().unwrap_or_else(|e| e.into_inner());
            if login.is_some() {
                return false;
            }
            if initial.is_some_and(|request| tx.try_send(request).is_err()) {
                return false;
            }
            *login = Some(tx);
            st.agent_state = "starting".into();
            if manual {
                st.emit_event(json!({"type":"agent_status","state":"starting"}));
            } else {
                st.emit_event(json!({"type":"turn_error","auth_issue":issue,"inline_login":true,"login_resume":true,"message":"Sign-in required"}));
            }
        }
        // No login process until the user explicitly asks for it.
        while let Some(req) = rx.recv().await {
            let external = self.agent_id == "claude" && req.action == "retry";
            if !external && req.action != "start" {
                if req.action == "resume" {
                    let _ = send(&req.viewer, &self.id, "unavailable", "").await;
                }
                continue;
            }
            let mut viewer = req.viewer;
            let run = async {
                // Explicit retry after signing in outside OMT. Reopen the
                // adapter to reload credentials; never request the token.
                if external {
                    return Ok(true);
                }
                send(&viewer, &self.id, "starting", "").await?;
                #[cfg(test)]
                let test_cli = self
                    .test_descriptor
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|d| d.env.get("TEST_LOGIN_CLI").map(PathBuf::from));
                #[cfg(not(test))]
                let test_cli: Option<PathBuf> = None;
                let mut command = if let Some(path) = test_cli {
                    Command::new(path)
                } else if bin == "pi-acp" {
                    // Mirror built-in Pi discovery, including its npx-only installation.
                    if let Some(path) = crate::acp_registry::find_executable(bin)
                        .or_else(|| crate::acp_registry::find_executable("openma-pi-acp"))
                    {
                        Command::new(path)
                    } else {
                        let mut cmd =
                            Command::new(crate::acp_registry::find_executable("npx").ok_or(())?);
                        cmd.args(["-y", "@openma/pi-acp"]);
                        cmd
                    }
                } else {
                    let path = crate::acp_registry::find_executable(bin)
                        .or_else(|| {
                            (bin == "qodercli")
                                .then(|| crate::acp_registry::find_executable("qoder"))
                                .flatten()
                        })
                        .ok_or(())?;
                    Command::new(path)
                };
                command.args(args);
                if bin == "opencode" {
                    let id = req.reply.trim();
                    if id.is_empty()
                        || id.len() > 100
                        || !id.starts_with(|c: char| c.is_ascii_alphanumeric())
                        || !id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                    {
                        return Err(());
                    }
                    command.args(["--provider", id]);
                }
                crate::agent_proxy::apply(command.as_std_mut(), &self.agent_id);
                configure_login_path(&mut command, bin, Path::new(&cwd), &crate::acp_registry::effective_agent_path());
                let child = command
                    .env("NO_COLOR", "1")
                    .env("BROWSER", "false")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|_| ())?;
                interact(child, bin == "opencode", &self.id, &mut viewer, &req.resume_key, &mut rx).await
            };
            match tokio::time::timeout(Duration::from_secs(600), run).await {
                Ok(Ok(true)) => (),
                result => {
                    let status = match result {
                        Ok(Ok(false)) => "cancelled",
                        Err(_) => "timeout",
                        _ => "failed",
                    };
                    let _ = send(&viewer, &self.id, status, "").await;
                    if manual {
                        break;
                    }
                    continue;
                }
            }
            let _guard = self.resume_lock.lock().await;
            let (generation, lease) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.explicit_kill || !st.running || st.child_gen != expected_gen || st.turn_active
                {
                    break;
                }
                let lease = st.begin_respawn_child();
                (st.child_gen, lease)
            };
            // begin_respawn_child retires the old process. respawn_child_and_open
            // increments the generation again when it installs the replacement.
            expected_gen = generation.saturating_add(1);
            self.terminate_child_process(Some(generation)).await;
            if let Some((proxy, token)) = lease {
                proxy.revoke_token(&token)
            }
            let mode = match resume.clone() {
                Some((session_id, fork)) => RespawnOpenMode::ExternalSession { session_id, fork },
                None => RespawnOpenMode::SwitchCwd {
                    prev_session_id: None,
                },
            };
            let _ = send(&viewer, &self.id, "restarting", "").await;
            match self.respawn_child_and_open(PathBuf::from(&cwd), mode).await {
                Ok((sid, _, events, ready)) => {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.child_gen != expected_gen || st.explicit_kill || !st.running {
                        break;
                    }
                    st.commit_cwd_live(cwd, sid, ready.clone());
                    st.emit_event(ready);
                    for event in events.into_iter().filter(|_| loading_history) {
                        st.emit_event(event);
                    }
                    drop(st);
                    self.login.lock().unwrap_or_else(|e| e.into_inner()).take();
                    self.notify_catalog();
                    return true;
                }
                Err(err) => {
                    if classify_startup_auth_issue(&self.agent_id, false, &err).is_none() {
                        let _ = send(&viewer, &self.id, "reopen_failed", "").await;
                        self.emit_event(json!({"type":"turn_error","message":err}));
                        self.finalize_exited(-1);
                        break;
                    }
                    let _ = send(&viewer, &self.id, "failed", "").await;
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.child_gen != expected_gen || st.explicit_kill {
                            break;
                        }
                        st.sleeping = false;
                        st.agent_state = "starting".into();
                    }
                }
            }
        }
        self.login.lock().unwrap_or_else(|e| e.into_inner()).take();
        if manual {
            let restored = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.running
                    && st.child_gen == expected_gen
                    && !st.explicit_kill
                    && st.agent_state == "starting"
                {
                    let next = if st.sleeping { "sleeping" } else { "idle" };
                    st.agent_state = next.into();
                    st.emit_event(json!({"type":"agent_status","state":next}));
                    !st.sleeping
                } else {
                    false
                }
            };
            if restored {
                self.drain_next_queued_prompt();
            }
        }
        false
    }
}
