//! Integration tests for `omtc ls` / `omtc attach` against a real pty-holder
//! in an isolated HOME.
//!
//! Isolation contract (crates/omtc/AGENTS.md "local attach"): every test runs
//! its omtc children with `HOME=<tempdir>` AND `USER=<nonexistent user>`. The
//! HOME isolates the holder socket/pid files; the fake USER neuters
//! `kill_orphan_holders()`, whose `pgrep -u $USER` would otherwise SIGKILL
//! the developer's real pty-holder while scanning under an untracked HOME.
//! Nothing mutates this process's environment, so tests run in parallel
//! safely — the holder socket paths are computed from the temp HOME, never
//! from the ambient one.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FAKE_USER: &str = "omt-attach-test-no-such-user";

struct HolderEnv {
    home: tempfile::TempDir,
}

impl HolderEnv {
    fn new() -> Self {
        Self {
            home: tempfile::TempDir::new().expect("temp home"),
        }
    }

    fn sock_path(&self) -> String {
        self.home
            .path()
            .join(".omt")
            .join("pty.sock")
            .to_string_lossy()
            .into_owned()
    }

    /// Kill the isolated holder so the TempDir can be reclaimed cleanly.
    fn teardown(&self) {
        let pid_path = self.home.path().join(".omt").join("pty-holder.pid");
        let Ok(pid) = std::fs::read_to_string(&pid_path) else {
            return;
        };
        let Ok(pid) = pid.trim().parse::<u32>() else {
            return;
        };
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .output();
        }
    }
}

impl Drop for HolderEnv {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Platform shell helper: (cmd, args) for `sh -c <script>` / `cmd /c <bat>`.
/// Scripts themselves are platform-specific (see the helpers below).
fn shell_cmd(script: &str) -> (String, Vec<String>) {
    #[cfg(unix)]
    {
        ("/bin/sh".to_string(), vec!["-c".to_string(), script.to_string()])
    }
    #[cfg(windows)]
    {
        ("cmd.exe".to_string(), vec!["/c".to_string(), script.to_string()])
    }
}

/// Print two lines, then stay alive so the preview settles on LINE_TWO.
fn preview_script() -> String {
    #[cfg(unix)]
    {
        "printf 'LINE_ONE\\nLINE_TWO\\n'; sleep 30".to_string()
    }
    #[cfg(windows)]
    {
        "echo LINE_ONE& echo LINE_TWO& ping -n 30 127.0.0.1 >nul".to_string()
    }
}

/// Echo stdin back, forever.
fn echo_forever_script() -> String {
    #[cfg(unix)]
    {
        "cat".to_string()
    }
    #[cfg(windows)]
    {
        "findstr \"^\"".to_string()
    }
}

/// Stay alive ~30s doing nothing.
fn sleep_script() -> String {
    #[cfg(unix)]
    {
        "sleep 30".to_string()
    }
    #[cfg(windows)]
    {
        "ping -n 30 127.0.0.1 >nul".to_string()
    }
}

/// Exit with code 7 after ~3s (enough margin for the attach child to spin
/// up, list, and connect before the session ends).
fn exit7_script() -> String {
    #[cfg(unix)]
    {
        "sleep 3; exit 7".to_string()
    }
    #[cfg(windows)]
    {
        "ping -n 4 127.0.0.1 >nul& exit /b 7".to_string()
    }
}

fn run_omtc(env: &HolderEnv, args: &[&str]) -> (Option<i32>, String, String) {
    let child = spawn_omtc(env, args, Stdio::null());
    let out = child.wait_with_output().expect("wait omtc");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn spawn_omtc(env: &HolderEnv, args: &[&str], stdin: Stdio) -> Child {
    Command::new(env!("CARGO_BIN_EXE_omtc"))
        .args(args)
        .env("HOME", env.home.path())
        .env("USER", FAKE_USER)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn omtc")
}

/// Create a session on the isolated holder via the same NDJSON IPC the
/// transport uses. Assumes the holder is already running (`omtc ls` first —
/// it auto-starts an idle holder).
fn create_session(env: &HolderEnv, session_id: &str, script: &str) {
    #[cfg(unix)]
    let mut stream: Box<dyn std::io::Write + Send> = Box::new(
        std::os::unix::net::UnixStream::connect(env.sock_path()).expect("connect holder"),
    );
    #[cfg(windows)]
    let mut stream: Box<dyn std::io::Write + Send> = {
        let port_path = std::path::Path::new(&env.sock_path()).with_extension("port");
        let content = std::fs::read_to_string(port_path).expect("holder port file");
        let mut lines = content.lines();
        let port: u16 = lines.next().unwrap().trim().parse().unwrap();
        let token = lines.next().map(str::trim).filter(|t| !t.is_empty());
        let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect holder");
        if let Some(token) = token {
            let mut clone = tcp.try_clone().expect("clone holder tcp");
            let auth = serde_json::json!({"type": "auth", "token": token});
            clone
                .write_all((auth.to_string() + "\n").as_bytes())
                .expect("send auth");
        }
        Box::new(tcp)
    };
    let (cmd, args) = shell_cmd(script);
    let msg = serde_json::json!({
        "type": "create",
        "session_id": session_id,
        "cmd": cmd,
        "args": args,
        "cols": 80,
        "rows": 24,
    });
    stream
        .write_all((msg.to_string() + "\n").as_bytes())
        .expect("send create");
    // Give the holder a moment to spawn the PTY before listing/attaching.
    std::thread::sleep(Duration::from_millis(300));
}

/// Spawn a stdout-draining thread so the child never blocks on a full pipe.
fn drain(child: &mut Child) -> Arc<Mutex<Vec<u8>>> {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut pipe = child.stdout.take().expect("child stdout");
    let sink = captured.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => sink.lock().unwrap().extend_from_slice(&chunk[..n]),
            }
        }
    });
    captured
}

fn output_contains(captured: &Arc<Mutex<Vec<u8>>>, needle: &[u8]) -> bool {
    captured
        .lock()
        .unwrap()
        .windows(needle.len())
        .any(|w| w == needle)
}

fn wait_output_contains(captured: &Arc<Mutex<Vec<u8>>>, needle: &[u8]) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if output_contains(captured, needle) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn wait_exit(child: &mut Child) -> Option<i32> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    panic!("omtc attach did not exit in time");
}

/// Ensure `omtc attach` exits within a timeout and return its stderr.
fn finish(child: &mut Child) -> (Option<i32>, String) {
    // stderr is piped but unused by the drain thread — read it after exit.
    let code = wait_exit(child);
    let mut err = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut err);
    }
    (code, err)
}

#[test]
fn ls_lists_sessions_with_cmdline_and_preview() {
    let env = HolderEnv::new();
    // First invocation auto-starts the isolated holder.
    let (code, out, err) = run_omtc(&env, &["ls"]);
    assert_eq!(code, Some(0), "ls on empty holder, err: {err}");
    assert!(out.contains("no sessions"), "out: {out}");

    create_session(
        &env,
        "aaaa1111-2222-3333-4444-555566667777",
        &preview_script(),
    );
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let (code, o, err) = run_omtc(&env, &["ls"]);
        assert_eq!(code, Some(0), "ls err: {err}");
        if o.contains("LINE_TWO") {
            out = o;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        out.contains("aaaa1111"),
        "ls must show the id prefix, out: {out}"
    );
    assert!(
        out.contains("LINE_TWO"),
        "ls must show the latest output line, out: {out}"
    );
    assert!(
        out.contains("LAST OUTPUT"),
        "ls must print the table header, out: {out}"
    );
}

#[test]
fn attach_headless_echo_and_detach() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]); // start holder
    let sid = "bbbb1111-2222-3333-4444-555566667777";
    create_session(&env, sid, &echo_forever_script());

    let mut child = spawn_omtc(&env, &["attach", sid], Stdio::piped());
    let captured = drain(&mut child);
    let mut stdin = child.stdin.take().expect("attach stdin");
    stdin.write_all(b"hello-attach\n").expect("write input");
    stdin.flush().expect("flush input");

    assert!(
        wait_output_contains(&captured, b"hello-attach"),
        "attach must relay PTY output, got: {:?}",
        String::from_utf8_lossy(&captured.lock().unwrap())
    );
    stdin.write_all(b"\x01d").expect("write detach");
    stdin.flush().expect("flush detach");
    let (code, _) = finish(&mut child);
    assert_eq!(code, Some(0), "detach must exit 0");
}

#[test]
fn attach_reports_session_exit_code() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let sid = "cccc1111-2222-3333-4444-555566667777";
    create_session(&env, sid, &exit7_script());

    let mut child = spawn_omtc(&env, &["attach", sid], Stdio::piped());
    let _ = drain(&mut child);
    let (code, err) = finish(&mut child);
    assert_eq!(code, Some(7), "session exit code must propagate, err: {err}");
}

#[test]
fn attach_ambiguous_prefix_lists_candidates() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    create_session(&env, "dddd1111-0000-0000-0000-000000000001", &sleep_script());
    create_session(&env, "dddd1111-0000-0000-0000-000000000002", &sleep_script());
    let (code, _out, err) = run_omtc(&env, &["attach", "dddd1111"]);
    assert_eq!(code, Some(1));
    assert!(
        err.contains("ambiguous") && err.contains("0001") && err.contains("0002"),
        "err must list candidates: {err}"
    );
}

#[test]
fn attach_unknown_session_errors() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let (code, _out, err) = run_omtc(&env, &["attach", "ffffffff-0000"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("no session matches"), "err: {err}");
}

#[test]
fn attach_no_sessions_non_tty_prints_table_and_exits() {
    let env = HolderEnv::new();
    let (code, out, err) = run_omtc(&env, &["attach"]);
    assert_eq!(code, Some(1), "err: {err}");
    assert!(
        out.contains("no sessions"),
        "non-tty no-arg attach prints the table hint, out: {out}"
    );
}

#[test]
fn attach_single_session_headless_shows_table() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let sid = "eeee1111-2222-3333-4444-555566667777";
    create_session(&env, sid, &echo_forever_script());

    // No id argument: headless never attaches directly (the picker needs a
    // tty) — it lists the session and exits 1, single session included.
    // spawn+finish (15s deadline) so a regression to direct attach fails
    // fast instead of hanging forever on the never-exiting session.
    let mut child = spawn_omtc(&env, &["attach"], Stdio::piped());
    let captured = drain(&mut child);
    let (code, err) = finish(&mut child);
    let out = format!("{}{}", String::from_utf8_lossy(&captured.lock().unwrap()), err);
    assert_eq!(code, Some(1));
    assert!(
        out.contains(&sid[..8]),
        "single-session no-arg attach must list the session, out: {out}"
    );
    assert!(
        out.contains("non-interactive terminal"),
        "headless no-arg attach must point at `omtc attach <id>`, out: {out}"
    );
}

#[test]
fn attach_ctrl_a_ctrl_d_detaches_headless() {
    // Screen parity: Ctrl+A Ctrl+D (Ctrl held through both keys) detaches
    // instead of forwarding 0x04 — an EOF would kill the session shell.
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let sid = "dddd4444-2222-3333-4444-555566667777";
    create_session(&env, sid, &echo_forever_script());
    let mut child = spawn_omtc(&env, &["attach", sid], Stdio::piped());
    drain(&mut child); // keep stdout flowing; the detach notice is on stderr
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(b"\x01\x04").expect("detach");
    stdin.flush().expect("flush");
    let (code, out) = finish(&mut child);
    assert_eq!(code, Some(0), "Ctrl+A Ctrl+D must detach cleanly: {out}");
    assert!(out.contains("detached"), "must print the detach notice: {out}");
}

#[cfg(unix)]
#[test]
fn attach_refuses_when_run_inside_the_session_itself() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let sid = "ffff0000-2222-3333-4444-555566667777";
    // The session's own command is `omtc attach <itself>` — running INSIDE
    // the very terminal it wants to relay. Without the guard this loops the
    // session's output back into itself; with it, the inner attach refuses.
    let err_file = std::env::temp_dir().join(format!("omtc-selfguard-{sid}.err"));
    let _ = std::fs::remove_file(&err_file);
    create_session(
        &env,
        sid,
        &format!(
            "{} attach {} 2>{}",
            env!("CARGO_BIN_EXE_omtc"),
            sid,
            err_file.display()
        ),
    );

    let mut refusal = std::fs::read_to_string(&err_file).unwrap_or_default();
    for _ in 0..20 {
        if refusal.contains("refusing:") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        refusal = std::fs::read_to_string(&err_file).unwrap_or_default();
    }
    assert!(
        refusal.contains("refusing:"),
        "inner self-attach must refuse, stderr: {refusal:?}"
    );
    assert!(
        refusal.contains(&sid[..8]),
        "refusal must name the session, stderr: {refusal:?}"
    );
}

#[cfg(unix)]
#[test]
fn attach_literal_ctrl_a_reaches_session() {
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let sid = "abcf1111-2222-3333-4444-555566667777";
    // cat -A shows 0x01 as ^A.
    create_session(&env, sid, "cat -A");
    let mut child = spawn_omtc(&env, &["attach", sid], Stdio::piped());
    let captured = drain(&mut child);
    let mut stdin = child.stdin.take().expect("stdin");
    // Ctrl+A a must deliver a single literal Ctrl+A byte.
    stdin.write_all(b"\x01a").expect("write literal");
    stdin.flush().expect("flush");
    assert!(
        wait_output_contains(&captured, b"^A"),
        "Ctrl+A a must send exactly one literal ^A, got: {:?}",
        String::from_utf8_lossy(&captured.lock().unwrap())
    );
    // ...and it must be a single byte, not two (cat -A would show ^Aa).
    assert!(
        !output_contains(&captured, b"^Aa"),
        "must not forward the trailing 'a': {:?}",
        String::from_utf8_lossy(&captured.lock().unwrap())
    );
    stdin.write_all(b"\x01d").expect("detach");
    stdin.flush().expect("flush");
    let (code, _) = finish(&mut child);
    assert_eq!(code, Some(0));
}

#[test]
fn attach_broken_stdout_pipe_ends_attach() {
    // `omtc attach … | head` — the consumer leaves; the attach must END
    // (exit 2), not spin writing to a dead pipe.
    let env = HolderEnv::new();
    let _ = run_omtc(&env, &["ls"]);
    let sid = "feed1111-2222-3333-4444-555566667777";
    create_session(&env, sid, &echo_forever_script());

    let mut child = spawn_omtc(&env, &["attach", sid], Stdio::piped());
    // Read directly (no drain thread) so we can CLOSE our end.
    let mut out = child.stdout.take().expect("stdout");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut seen = Vec::new();
    let mut chunk = [0u8; 1024];
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !seen.windows(4).any(|w| w == b"pipe") {
        stdin.write_all(b"pipe\n").expect("write");
        stdin.flush().expect("flush");
        let n = out.read(&mut chunk).unwrap_or(0);
        if n > 0 {
            seen.extend_from_slice(&chunk[..n]);
        }
    }
    assert!(
        seen.windows(4).any(|w| w == b"pipe"),
        "expected echo output first, got: {:?}",
        String::from_utf8_lossy(&seen)
    );
    drop(out); // consumer goes away
    // More output → EPIPE inside omtc → fatal exit.
    stdin.write_all(b"more\nmore\nmore\n").expect("write");
    stdin.flush().expect("flush");
    let (code, err) = finish(&mut child);
    assert_eq!(code, Some(2), "broken stdout must end the attach, err: {err}");
}
