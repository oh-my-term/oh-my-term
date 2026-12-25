//! Independent remote command execution (`omtc device exec` / `omtc device run`) on the `omtc` daemon.
//!
//! Runs a command asynchronously without creating a session or disturbing any
//! foreground PTY. When `session_id` is provided, inherits that session's live
//! working directory and environment (best-effort on Linux/macOS, falling back
//! to catalog `cwd` and daemon env). When `session_id` is omitted/empty, runs
//! directly in `cwd` (or the remote user's home directory) with zero session
//! creation and zero leftover state.
//!
//! On Unix, the `omtc` transport process sets `SIGCHLD = SIG_IGN` (see
//! `detached_spawn.rs`) so detached `omtc-holder` children are auto-reaped.
//! Calling `waitpid` directly in the transport therefore races with kernel
//! auto-reaping (`ECHILD`). Instead, Unix exec runs through a minimal sync-only
//! `omtc internal exec` helper that resets `SIGCHLD = SIG_DFL`, inherits the
//! stdout/stderr pipes directly (zero extra copy), waits on the target command,
//! and writes the structured exit/error verdict to fd 3.
//!
//! Streams `stdout` and `stderr` chunks back over the E2E-encrypted `@device`
//! `TypeListSessionsReply` channel with the caller's `req_id`, followed by an
//! `exit` or `error` event.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use omtc_lib::ws::TerminalMessage;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const MAX_CONCURRENT_EXECS: usize = 8;
const STREAM_CHUNK_BYTES: usize = 32 * 1024;
#[cfg(unix)]
const STATUS_PIPE_FD: libc::c_int = 3;

#[derive(Default)]
pub(crate) struct ExecRegistry {
    active: Mutex<HashMap<String, CancellationToken>>,
}

impl ExecRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn insert(&self, req_id: &str, token: CancellationToken) -> Result<(), String> {
        let mut map = self.active.lock().unwrap();
        if map.len() >= MAX_CONCURRENT_EXECS {
            return Err("too many concurrent exec requests on this connection".into());
        }
        if map.contains_key(req_id) {
            return Err("duplicate exec request id".into());
        }
        map.insert(req_id.to_string(), token);
        Ok(())
    }

    fn cancel(&self, req_id: &str) -> bool {
        if let Some(tok) = self.active.lock().unwrap().get(req_id) {
            tok.cancel();
            true
        } else {
            false
        }
    }

    fn remove(&self, req_id: &str) {
        self.active.lock().unwrap().remove(req_id);
    }
}

#[derive(Debug, Deserialize)]
struct ExecStartRequest {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: Option<String>,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    shell: bool,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Debug, Clone)]
struct SessionExecContext {
    cwd: PathBuf,
    env: Option<HashMap<String, String>>,
}

#[cfg(unix)]
#[derive(Debug, Serialize, Deserialize)]
struct HelperSpec {
    cmd: String,
    args: Vec<String>,
    shell: bool,
    cwd: String,
    env: Option<HashMap<String, String>>,
}

#[cfg(unix)]
#[derive(Debug, Serialize, Deserialize)]
struct HelperOutcome {
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    error: Option<String>,
}

/// Sync-only fast path invoked as `omtc internal exec` on Unix.
/// Reads a `HelperSpec` JSON blob from stdin, resets `SIGCHLD = SIG_DFL`, runs
/// the target command with inherited stdout/stderr pipes, and writes a JSON
/// `HelperOutcome` to fd 3.
#[cfg(unix)]
pub(crate) fn run_internal_exec_helper() {
    use std::io::{Read, Write};
    use std::os::unix::io::FromRawFd;

    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }

    let mut status_out = unsafe { std::fs::File::from_raw_fd(STATUS_PIPE_FD) };
    let write_outcome = |out: &mut std::fs::File, outcome: HelperOutcome| {
        if let Ok(bytes) = serde_json::to_vec(&outcome) {
            let _ = out.write_all(&bytes);
            let _ = out.flush();
        }
    };

    let mut spec_bytes = Vec::new();
    if let Err(e) = std::io::stdin().read_to_end(&mut spec_bytes) {
        write_outcome(
            &mut status_out,
            HelperOutcome {
                exit_code: None,
                error: Some(format!("reading exec spec: {e}")),
            },
        );
        return;
    }
    let spec: HelperSpec = match serde_json::from_slice(&spec_bytes) {
        Ok(s) => s,
        Err(e) => {
            write_outcome(
                &mut status_out,
                HelperOutcome {
                    exit_code: None,
                    error: Some(format!("invalid exec spec: {e}")),
                },
            );
            return;
        }
    };

    let mut cmd = build_std_command(&spec.cmd, &spec.args, spec.shell, spec.env.as_ref());
    cmd.current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            write_outcome(
                &mut status_out,
                HelperOutcome {
                    exit_code: None,
                    error: Some(format!("failed to spawn '{}': {e}", spec.cmd)),
                },
            );
            return;
        }
    };

    match child.wait() {
        Ok(status) => {
            write_outcome(
                &mut status_out,
                HelperOutcome {
                    exit_code: Some(status_to_exit_code(status)),
                    error: None,
                },
            );
        }
        Err(e) => {
            write_outcome(
                &mut status_out,
                HelperOutcome {
                    exit_code: None,
                    error: Some(format!("waiting for command: {e}")),
                },
            );
        }
    }
}

pub(crate) fn handle_exec_cancel(
    registry: &ExecRegistry,
    ws_tx: mpsc::Sender<TerminalMessage>,
    control_sid: String,
    req_id: String,
    request: &serde_json::Value,
) {
    let target_req_id = request
        .get("exec_req_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let cancelled = !target_req_id.is_empty() && registry.cancel(target_req_id);
    let _ = ws_tx.try_send(TerminalMessage {
        msg_type: "list_sessions_reply".into(),
        session_id: control_sid,
        req_id,
        data: serde_json::json!({
            "exec_event": "cancelled",
            "cancelled": cancelled,
        })
        .to_string(),
        ..Default::default()
    });
}

pub(crate) fn handle_exec_start(
    registry: Arc<ExecRegistry>,
    holder_sock: String,
    ws_tx: mpsc::Sender<TerminalMessage>,
    control_sid: String,
    req_id: String,
    request: serde_json::Value,
    viewer_cancel: CancellationToken,
) {
    let parsed: ExecStartRequest = match serde_json::from_value(request) {
        Ok(r) => r,
        Err(e) => {
            let _ = ws_tx.try_send(reply_frame(
                &control_sid,
                &req_id,
                serde_json::json!({ "exec_event": "error", "error": format!("invalid exec request: {e}") }),
            ));
            return;
        }
    };
    if parsed.cmd.trim().is_empty() {
        let _ = ws_tx.try_send(reply_frame(
            &control_sid,
            &req_id,
            serde_json::json!({ "exec_event": "error", "error": "command must not be empty" }),
        ));
        return;
    }

    let exec_cancel = viewer_cancel.child_token();
    if let Err(e) = registry.insert(&req_id, exec_cancel.clone()) {
        let _ = ws_tx.try_send(reply_frame(
            &control_sid,
            &req_id,
            serde_json::json!({ "exec_event": "error", "error": e }),
        ));
        return;
    }

    tokio::spawn(async move {
        let result = run_exec_task(
            &holder_sock,
            &ws_tx,
            &control_sid,
            &req_id,
            parsed,
            exec_cancel,
        )
        .await;
        registry.remove(&req_id);
        if let Err(err) = result {
            let _ = ws_tx
                .send(reply_frame(
                    &control_sid,
                    &req_id,
                    serde_json::json!({ "exec_event": "error", "error": err }),
                ))
                .await;
        }
    });
}

fn reply_frame(control_sid: &str, req_id: &str, body: serde_json::Value) -> TerminalMessage {
    TerminalMessage {
        msg_type: "list_sessions_reply".into(),
        session_id: control_sid.to_string(),
        req_id: req_id.to_string(),
        data: body.to_string(),
        ..Default::default()
    }
}

#[cfg(unix)]
fn create_cloexec_pipe() -> Result<(std::os::unix::io::OwnedFd, std::os::unix::io::OwnedFd), String>
{
    use std::os::unix::io::FromRawFd;
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(format!("pipe: {}", std::io::Error::last_os_error()));
    }
    for fd in fds {
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Ok(unsafe {
        (
            std::os::unix::io::OwnedFd::from_raw_fd(fds[0]),
            std::os::unix::io::OwnedFd::from_raw_fd(fds[1]),
        )
    })
}

#[cfg(unix)]
async fn run_exec_task(
    holder_sock: &str,
    ws_tx: &mpsc::Sender<TerminalMessage>,
    control_sid: &str,
    req_id: &str,
    req: ExecStartRequest,
    cancel: CancellationToken,
) -> Result<(), String> {
    use std::os::unix::io::AsRawFd;
    use tokio::io::AsyncWriteExt;

    let ctx = resolve_session_exec_context(holder_sock, &req.session_id, req.cwd.as_deref()).await?;
    let cwd_display = crate::device_paths::display_directory(&ctx.cwd);
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let (status_read_fd, status_write_fd) = create_cloexec_pipe()?;
    let write_raw = status_write_fd.as_raw_fd();

    let spec = HelperSpec {
        cmd: req.cmd.clone(),
        args: req.args.clone(),
        shell: req.shell,
        cwd: ctx.cwd.to_string_lossy().into_owned(),
        env: ctx.env.clone(),
    };
    let spec_bytes = serde_json::to_vec(&spec).map_err(|e| format!("encode exec spec: {e}"))?;

    let mut command = tokio::process::Command::new(exe);
    command
        .args(["internal", "exec"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    unsafe {
        command.pre_exec(move || {
            libc::setpgid(0, 0);
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);
            if write_raw != STATUS_PIPE_FD {
                if libc::dup2(write_raw, STATUS_PIPE_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if libc::fcntl(STATUS_PIPE_FD, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to spawn exec helper: {e}"))?;
    // Close parent's copy of status_write_fd immediately so status_read_fd sees
    // EOF the moment the helper exits.
    drop(status_write_fd);
    let helper_pid = child.id();

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&spec_bytes).await;
        let _ = stdin.shutdown().await;
    }

    let stdout_task = spawn_stream_pump(child.stdout.take(), ws_tx.clone(), control_sid, req_id, "stdout");
    let stderr_task = spawn_stream_pump(child.stderr.take(), ws_tx.clone(), control_sid, req_id, "stderr");

    let status_file: std::fs::File = status_read_fd.into();
    let mut status_reader = tokio::fs::File::from_std(status_file);
    let read_outcome = async {
        let mut buf = Vec::new();
        status_reader
            .read_to_end(&mut buf)
            .await
            .map_err(|e| format!("reading exec status: {e}"))?;
        Ok::<Vec<u8>, String>(buf)
    };

    let timeout_dur = req.timeout_secs.filter(|&s| s > 0).map(Duration::from_secs);
    let outcome_bytes: Result<Vec<u8>, String> = match timeout_dur {
        Some(dur) => {
            tokio::select! {
                _ = cancel.cancelled() => {
                    kill_child_tree(&mut child, helper_pid).await;
                    Err("command cancelled".into())
                }
                _ = tokio::time::sleep(dur) => {
                    kill_child_tree(&mut child, helper_pid).await;
                    Err(format!("command timed out after {}s", dur.as_secs()))
                }
                res = read_outcome => res,
            }
        }
        None => {
            tokio::select! {
                _ = cancel.cancelled() => {
                    kill_child_tree(&mut child, helper_pid).await;
                    Err("command cancelled".into())
                }
                res = read_outcome => res,
            }
        }
    };

    // Wait briefly for stdout/stderr pipes to drain before sending final exit/error.
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = stdout_task.await;
        let _ = stderr_task.await;
    })
    .await;

    // Best-effort reap if SIGCHLD wasn't SIG_IGN (e.g. unit tests); ignore ECHILD.
    let _ = child.try_wait();

    let raw = outcome_bytes?;
    if raw.is_empty() {
        return Err("exec helper exited unexpectedly without reporting status".into());
    }
    let outcome: HelperOutcome =
        serde_json::from_slice(&raw).map_err(|e| format!("invalid exec status payload: {e}"))?;
    if let Some(err) = outcome.error {
        return Err(err);
    }
    let exit_code = outcome.exit_code.unwrap_or(1);
    let _ = ws_tx
        .send(reply_frame(
            control_sid,
            req_id,
            serde_json::json!({
                "exec_event": "exit",
                "exit_code": exit_code,
                "cwd": cwd_display,
            }),
        ))
        .await;
    Ok(())
}

#[cfg(not(unix))]
async fn run_exec_task(
    holder_sock: &str,
    ws_tx: &mpsc::Sender<TerminalMessage>,
    control_sid: &str,
    req_id: &str,
    req: ExecStartRequest,
    cancel: CancellationToken,
) -> Result<(), String> {
    let ctx = resolve_session_exec_context(holder_sock, &req.session_id, req.cwd.as_deref()).await?;
    let cwd_display = crate::device_paths::display_directory(&ctx.cwd);

    let mut command = tokio::process::Command::from(build_std_command(
        &req.cmd,
        &req.args,
        req.shell,
        ctx.env.as_ref(),
    ));
    command
        .current_dir(&ctx.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to spawn '{}': {e}", req.cmd))?;
    let child_pid = child.id();

    let stdout_task = spawn_stream_pump(child.stdout.take(), ws_tx.clone(), control_sid, req_id, "stdout");
    let stderr_task = spawn_stream_pump(child.stderr.take(), ws_tx.clone(), control_sid, req_id, "stderr");

    let timeout_dur = req.timeout_secs.filter(|&s| s > 0).map(Duration::from_secs);
    let wait_outcome: Result<std::process::ExitStatus, String> = match timeout_dur {
        Some(dur) => {
            tokio::select! {
                _ = cancel.cancelled() => {
                    kill_child_tree(&mut child, child_pid).await;
                    Err("command cancelled".into())
                }
                _ = tokio::time::sleep(dur) => {
                    kill_child_tree(&mut child, child_pid).await;
                    Err(format!("command timed out after {}s", dur.as_secs()))
                }
                status = child.wait() => status.map_err(|e| format!("waiting for command: {e}")),
            }
        }
        None => {
            tokio::select! {
                _ = cancel.cancelled() => {
                    kill_child_tree(&mut child, child_pid).await;
                    Err("command cancelled".into())
                }
                status = child.wait() => status.map_err(|e| format!("waiting for command: {e}")),
            }
        }
    };

    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = stdout_task.await;
        let _ = stderr_task.await;
    })
    .await;

    let status = wait_outcome?;
    let exit_code = status_to_exit_code(status);
    let _ = ws_tx
        .send(reply_frame(
            control_sid,
            req_id,
            serde_json::json!({
                "exec_event": "exit",
                "exit_code": exit_code,
                "cwd": cwd_display,
            }),
        ))
        .await;
    Ok(())
}

fn spawn_stream_pump<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    reader: Option<R>,
    tx: mpsc::Sender<TerminalMessage>,
    control_sid: &str,
    req_id: &str,
    event_name: &'static str,
) -> tokio::task::JoinHandle<()> {
    let sid = control_sid.to_string();
    let rid = req_id.to_string();
    tokio::spawn(async move {
        if let Some(mut reader) = reader {
            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        let msg = reply_frame(
                            &sid,
                            &rid,
                            serde_json::json!({
                                "exec_event": event_name,
                                "data_b64": STANDARD.encode(&buf[..n]),
                            }),
                        );
                        if tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    })
}

async fn kill_child_tree(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid
        && p > 0
        && p <= i32::MAX as u32
    {
        unsafe {
            libc::kill(-(p as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
}

fn status_to_exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

fn build_std_command(
    cmd: &str,
    args: &[String],
    shell: bool,
    env: Option<&HashMap<String, String>>,
) -> std::process::Command {
    let mut command = if shell {
        #[cfg(unix)]
        {
            let shell_bin = env
                .and_then(|e| e.get("SHELL"))
                .cloned()
                .or_else(|| std::env::var("SHELL").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "/bin/sh".to_string());
            let mut c = std::process::Command::new(shell_bin);
            c.arg("-c").arg(cmd);
            if !args.is_empty() {
                c.arg("--").args(args);
            }
            c
        }
        #[cfg(windows)]
        {
            let mut c = std::process::Command::new("cmd.exe");
            let mut line = cmd.to_string();
            for a in args {
                line.push(' ');
                line.push_str(a);
            }
            c.arg("/C").arg(line);
            c
        }
    } else {
        let mut c = std::process::Command::new(cmd);
        c.args(args);
        c
    };

    if let Some(env_map) = env {
        command.env_clear();
        command.envs(env_map);
    }
    command
}

fn resolve_explicit_cwd(raw: &str, base: Option<&std::path::Path>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    let candidate = if trimmed == "~" {
        default_home_dir()
    } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        default_home_dir().join(rest)
    } else {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            p
        } else {
            base.map(PathBuf::from)
                .unwrap_or_else(default_home_dir)
                .join(p)
        }
    };
    if !candidate.is_dir() {
        return Err(format!("working directory '{}' does not exist", candidate.display()));
    }
    Ok(candidate)
}

async fn resolve_session_exec_context(
    holder_sock: &str,
    session_id: &str,
    explicit_cwd: Option<&str>,
) -> Result<SessionExecContext, String> {
    let sid = session_id.trim();
    let explicit = explicit_cwd.map(str::trim).filter(|s| !s.is_empty());

    if sid.is_empty() {
        let cwd = match explicit {
            Some(dir) => resolve_explicit_cwd(dir, None)?,
            None => default_home_dir(),
        };
        return Ok(SessionExecContext { cwd, env: None });
    }

    let live_pid = match crate::runtime::list_holder_sessions(holder_sock, false).await {
        Ok((sessions, _)) => sessions
            .into_iter()
            .find(|s| s.id == sid && s.running)
            .map(|s| s.pid),
        Err(_) => None,
    };

    let catalog_row = read_catalog_session_row(sid);
    if live_pid.is_none() && catalog_row.is_none() {
        return Err(format!("session '{sid}' not found"));
    }

    let live_cwd = live_pid.and_then(read_process_cwd);
    let catalog_cwd = catalog_row
        .as_ref()
        .and_then(|row| row.cwd.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir());

    let session_cwd = live_cwd
        .or(catalog_cwd)
        .unwrap_or_else(default_home_dir);
    let cwd = match explicit {
        Some(dir) => resolve_explicit_cwd(dir, Some(&session_cwd))?,
        None => session_cwd,
    };

    let env = live_pid.and_then(read_process_env);

    Ok(SessionExecContext { cwd, env })
}

#[derive(Deserialize)]
struct MinimalCatalogRow {
    #[serde(default)]
    status: String,
    #[serde(default)]
    cwd: Option<String>,
}

fn read_catalog_session_row(session_id: &str) -> Option<MinimalCatalogRow> {
    let path = omtc_lib::config::ClientConfig::default_config_path()
        .with_file_name("device-sessions.json");
    let bytes = std::fs::read(&path).ok()?;
    let mut rows: HashMap<String, MinimalCatalogRow> = serde_json::from_slice(&bytes).ok()?;
    let row = rows.remove(session_id)?;
    if row.status == "deleted" {
        return None;
    }
    Some(row)
}

fn default_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

#[cfg(target_os = "linux")]
fn read_process_cwd(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    path.is_dir().then_some(path)
}

#[cfg(target_os = "macos")]
fn read_process_cwd(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    let output = std::process::Command::new("/usr/sbin/lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('n') {
            let pb = PathBuf::from(p);
            if pb.is_dir() {
                return Some(pb);
            }
        }
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_process_cwd(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
fn read_process_env(pid: u32) -> Option<HashMap<String, String>> {
    if pid == 0 {
        return None;
    }
    let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let mut env = HashMap::new();
    for entry in bytes.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Ok(s) = std::str::from_utf8(entry) else {
            continue;
        };
        if let Some((k, v)) = s.split_once('=')
            && !k.is_empty()
            && !k.contains('\0')
        {
            env.insert(k.to_string(), v.to_string());
        }
    }
    if env.is_empty() {
        return None;
    }
    Some(env)
}

#[cfg(not(target_os = "linux"))]
fn read_process_env(_pid: u32) -> Option<HashMap<String, String>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_current_process_cwd_and_env() {
        let pid = std::process::id();
        let cwd = read_process_cwd(pid).expect("cwd of self");
        assert_eq!(cwd, std::env::current_dir().unwrap());
        let env = read_process_env(pid).expect("env of self");
        assert!(!env.is_empty());
    }

    #[test]
    fn exec_registry_caps_concurrency_and_cancels() {
        let reg = ExecRegistry::new();
        let tok = CancellationToken::new();
        reg.insert("r1", tok.clone()).unwrap();
        assert!(reg.insert("r1", CancellationToken::new()).is_err());
        assert!(reg.cancel("r1"));
        assert!(tok.is_cancelled());
        reg.remove("r1");
        assert!(!reg.cancel("r1"));
    }

    #[tokio::test]
    async fn sessionless_exec_context_uses_home_or_explicit_cwd() {
        let home_ctx = resolve_session_exec_context("/nonexistent.sock", "", None)
            .await
            .expect("sessionless default home");
        assert_eq!(home_ctx.cwd, default_home_dir());
        assert!(home_ctx.env.is_none());

        let tmp = tempfile::tempdir().unwrap();
        let explicit = resolve_session_exec_context(
            "/nonexistent.sock",
            "",
            Some(tmp.path().to_str().unwrap()),
        )
        .await
        .expect("explicit cwd");
        assert_eq!(explicit.cwd, tmp.path());

        let tilde = resolve_session_exec_context("/nonexistent.sock", "", Some("~"))
            .await
            .expect("tilde expands to home");
        assert_eq!(tilde.cwd, default_home_dir());

        let missing = resolve_session_exec_context(
            "/nonexistent.sock",
            "",
            Some("/definitely-does-not-exist-omt-dir-999"),
        )
        .await;
        assert!(missing.is_err());
    }
}
