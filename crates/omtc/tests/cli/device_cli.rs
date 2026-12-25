//! End-to-end integration tests for `omtc device` (`add`, `ls`, `rm`,
//! `pubkey`, `new`, `attach`, `run`, `close`) between two real, isolated
//! `omtc` processes over Direct TCP (`/ws/device` + `auth_v2` E2EE).

#![cfg(unix)]

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const FAKE_USER: &str = "omt-device-test-no-such-user";

struct IsolatedHome {
    dir: tempfile::TempDir,
    children: Vec<Child>,
}

impl IsolatedHome {
    fn new() -> Self {
        Self {
            dir: tempfile::TempDir::new().expect("temp home"),
            children: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_omtc"));
        c.env("HOME", self.path())
            .env("USER", FAKE_USER)
            .env("OMT_DISABLE_P2P", "1");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().expect("spawn omtc")
    }

    fn run_with_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        let mut child = self
            .cmd()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn omtc");
        if let Some(mut sin) = child.stdin.take() {
            sin.write_all(stdin_bytes).expect("write stdin");
        }
        child.wait_with_output().expect("wait omtc")
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        for pid_file in ["terminal.pid", "pty-holder.pid"] {
            let path = self.path().join(".omt").join(pid_file);
            if let Ok(raw) = std::fs::read_to_string(&path)
                && let Ok(pid) = raw.trim().parse::<i32>()
                && pid > 0
            {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn wait_for_tcp_port(addr: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("remote omtc direct listener did not open {addr} within {timeout:?}");
}

#[test]
fn device_cli_full_e2e_flow() {
    let mut remote = IsolatedHome::new();
    let client = IsolatedHome::new();

    // Disable public DERP discovery on the isolated remote so tests stay 100% local.
    let remote_omt = remote.path().join(".omt");
    std::fs::create_dir_all(&remote_omt).unwrap();
    std::fs::write(
        remote_omt.join("client.conf"),
        "tailscale_derp_servers = \"none\"\n",
    )
    .unwrap();

    let auth_keys_path: PathBuf = remote.path().join("authorized_keys");
    std::fs::write(&auth_keys_path, "").unwrap();

    let port = free_loopback_port();
    let listen_addr = format!("127.0.0.1:{port}");

    let daemon = remote
        .cmd()
        .args([
            "start",
            "--direct",
            "--listen",
            &listen_addr,
            "--authorized-keys",
            auth_keys_path.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn remote omtc");
    remote.children.push(daemon);

    wait_for_tcp_port(&listen_addr, Duration::from_secs(15));

    // Wait briefly for `direct.listen` record so `omtc tofu` includes the bound address.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut tofu_yaml = String::new();
    while Instant::now() < deadline {
        let out = remote.run(&["tofu"]);
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            if text.contains(&listen_addr) && text.contains("identity_sha256:") {
                tofu_yaml = text;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        tofu_yaml.contains(&listen_addr),
        "omtc tofu did not include {listen_addr}: {tofu_yaml}"
    );

    // 1. Client pubkey generation.
    let pk_out = client.run(&["device", "pubkey"]);
    assert!(
        pk_out.status.success(),
        "device pubkey failed: {}",
        String::from_utf8_lossy(&pk_out.stderr)
    );
    let pubkey_line = String::from_utf8_lossy(&pk_out.stdout).trim().to_string();
    assert!(
        pubkey_line.starts_with("ssh-ed25519 ") || pubkey_line.starts_with("ecdsa-sha2-nistp384 "),
        "unexpected pubkey: {pubkey_line}"
    );

    // 2. Before authorizing client key, `device add` must fail closed with unauthorized.
    let unauth = client.run(&["device", "add", "box-unauth", &tofu_yaml]);
    assert!(!unauth.status.success(), "expected unauthorized rejection");
    assert!(
        String::from_utf8_lossy(&unauth.stderr).contains("rejected"),
        "expected rejection message, got: {}",
        String::from_utf8_lossy(&unauth.stderr)
    );

    // 3. Enroll client public key in remote authorized_keys.
    std::fs::write(&auth_keys_path, format!("{pubkey_line}\n")).unwrap();

    // 4. Test all 3 `omtc tofu` input modes for `device add`:
    //    (a) positional YAML string argument
    let add_arg = client.run(&["device", "add", "argbox", &tofu_yaml]);
    assert!(
        add_arg.status.success(),
        "device add (arg) failed: {}",
        String::from_utf8_lossy(&add_arg.stderr)
    );

    //    (b) --file <path>
    let yaml_file = client.path().join("remote-tofu.yml");
    std::fs::write(&yaml_file, &tofu_yaml).unwrap();
    let add_file = client.run(&[
        "device",
        "add",
        "filebox",
        "--file",
        yaml_file.to_str().unwrap(),
    ]);
    assert!(
        add_file.status.success(),
        "device add (--file) failed: {}",
        String::from_utf8_lossy(&add_file.stderr)
    );

    //    (c) piped stdin
    let add_stdin = client.run_with_stdin(&["device", "add", "stdinbox"], tofu_yaml.as_bytes());
    assert!(
        add_stdin.status.success(),
        "device add (stdin) failed: {}",
        String::from_utf8_lossy(&add_stdin.stderr)
    );

    // 5. `omtc device ls` lists all added devices (text & --json), and `device help <subcommand>` works.
    let help_exec = client.run(&["device", "help", "exec"]);
    assert!(help_exec.status.success());
    assert!(String::from_utf8_lossy(&help_exec.stdout).contains("Usage: omtc device exec"));

    let pub_json = client.run(&["device", "pubkey", "--json"]);
    assert!(pub_json.status.success());
    let pub_doc: serde_json::Value =
        serde_json::from_slice(&pub_json.stdout).expect("valid pubkey json");
    assert_eq!(pub_doc["ok"], true);
    let pk = pub_doc["pubkey"].as_str().unwrap_or("");
    assert!(pk.starts_with("ecdsa-") || pk.starts_with("ssh-"), "unexpected pubkey: {pk}");

    let ls_dev = client.run(&["device", "ls"]);
    assert!(ls_dev.status.success());
    let ls_dev_str = String::from_utf8_lossy(&ls_dev.stdout);
    assert!(ls_dev_str.contains("argbox"));
    assert!(ls_dev_str.contains("filebox"));
    assert!(ls_dev_str.contains("stdinbox"));

    let ls_dev_json = client.run(&["device", "ls", "--json"]);
    assert!(ls_dev_json.status.success());
    let ls_dev_doc: serde_json::Value =
        serde_json::from_slice(&ls_dev_json.stdout).expect("valid ls devices json");
    assert_eq!(ls_dev_doc["ok"], true);
    assert_eq!(ls_dev_doc["devices"].as_array().unwrap().len(), 3);

    // 5b. Sessionless `omtc device exec` runs directly without creating or leaving any session!
    let exec_dir = remote.path().join("exec-only-dir");
    std::fs::create_dir_all(&exec_dir).unwrap();
    let exec_json = client.run(&[
        "device",
        "exec",
        "argbox",
        "--cwd",
        exec_dir.to_str().unwrap(),
        "--json",
        "--",
        "/bin/sh",
        "-c",
        "pwd; echo EXEC_ERR >&2",
    ]);
    assert!(
        exec_json.status.success(),
        "device exec --json failed: stdout={} stderr={}",
        String::from_utf8_lossy(&exec_json.stdout),
        String::from_utf8_lossy(&exec_json.stderr)
    );
    let exec_doc: serde_json::Value =
        serde_json::from_slice(&exec_json.stdout).expect("valid exec json");
    assert_eq!(exec_doc["ok"], true);
    assert_eq!(exec_doc["exit_code"], 0);
    assert!(exec_doc["session_id"].is_null());
    assert_eq!(
        std::fs::canonicalize(exec_doc["stdout"].as_str().unwrap().trim()).unwrap(),
        std::fs::canonicalize(&exec_dir).unwrap()
    );
    assert!(exec_doc["stderr"].as_str().unwrap().contains("EXEC_ERR"));

    // Confirm zero sessions were created by `device exec`.
    let ls_zero = client.run(&["device", "ls", "argbox", "--json"]);
    assert!(ls_zero.status.success());
    let ls_zero_doc: serde_json::Value =
        serde_json::from_slice(&ls_zero.stdout).expect("valid ls sessions json");
    assert_eq!(ls_zero_doc["ok"], true);
    assert_eq!(ls_zero_doc["sessions"].as_array().unwrap().len(), 0);

    // 6. Create two sessions with the same name ("work") — first one in a custom subdir.
    let work_dir = remote.path().join("project-sub");
    std::fs::create_dir_all(&work_dir).unwrap();
    let new1 = client.run(&[
        "device",
        "new",
        "argbox",
        "-n",
        "work",
        "--cwd",
        work_dir.to_str().unwrap(),
        "/bin/sh",
    ]);
    assert!(
        new1.status.success(),
        "device new #1 failed: {}",
        String::from_utf8_lossy(&new1.stderr)
    );
    let sid1 = String::from_utf8_lossy(&new1.stdout).trim().to_string();
    assert!(!sid1.is_empty(), "expected non-empty sid1");

    let new2 = client.run(&["device", "new", "argbox", "-n", "work", "/bin/sh"]);
    assert!(
        new2.status.success(),
        "device new #2 failed: {}",
        String::from_utf8_lossy(&new2.stderr)
    );
    let sid2 = String::from_utf8_lossy(&new2.stdout).trim().to_string();
    assert!(!sid2.is_empty() && sid2 != sid1);

    // 7. `omtc device ls argbox` lists both sessions.
    let ls_sess = client.run(&["device", "ls", "argbox"]);
    assert!(
        ls_sess.status.success(),
        "device ls argbox failed: {}",
        String::from_utf8_lossy(&ls_sess.stderr)
    );
    let ls_sess_str = String::from_utf8_lossy(&ls_sess.stdout);
    assert!(ls_sess_str.contains(&sid1[..8]), "missing sid1: {ls_sess_str}");
    assert!(ls_sess_str.contains(&sid2[..8]), "missing sid2: {ls_sess_str}");

    // 8. `omtc device run` executes independently in sid1's cwd and streams stdout/stderr/exit code.
    let run_pwd = client.run(&["device", "run", "argbox", &sid1, "pwd"]);
    assert!(
        run_pwd.status.success(),
        "device run pwd failed: {}",
        String::from_utf8_lossy(&run_pwd.stderr)
    );
    let expected_dir = std::fs::canonicalize(&work_dir).unwrap();
    let got_dir = std::fs::canonicalize(String::from_utf8_lossy(&run_pwd.stdout).trim()).unwrap();
    assert_eq!(got_dir, expected_dir);

    let run_streams = client.run(&[
        "device",
        "run",
        "argbox",
        &sid1,
        "--",
        "/bin/sh",
        "-c",
        "echo OUT_MARKER; echo ERR_MARKER >&2; exit 42",
    ]);
    assert_eq!(run_streams.status.code(), Some(42));
    assert!(
        String::from_utf8_lossy(&run_streams.stdout).contains("OUT_MARKER"),
        "stdout: {}",
        String::from_utf8_lossy(&run_streams.stdout)
    );
    assert!(
        String::from_utf8_lossy(&run_streams.stderr).contains("ERR_MARKER"),
        "stderr: {}",
        String::from_utf8_lossy(&run_streams.stderr)
    );

    // 9. Duplicate session name "work" in non-TTY mode must fail and list both IDs.
    let dup_run = client.run(&["device", "run", "argbox", "work", "pwd"]);
    assert!(!dup_run.status.success());
    let dup_err = String::from_utf8_lossy(&dup_run.stderr);
    assert!(dup_err.contains(&sid1), "expected sid1 in ambiguity error: {dup_err}");
    assert!(dup_err.contains(&sid2), "expected sid2 in ambiguity error: {dup_err}");

    let dup_attach = client.run(&["device", "attach", "argbox", "work"]);
    assert!(!dup_attach.status.success());
    let dup_attach_err = String::from_utf8_lossy(&dup_attach.stderr);
    assert!(dup_attach_err.contains(&sid1));
    assert!(dup_attach_err.contains(&sid2));

    // 10. `omtc device attach` over non-TTY stdin interacts with sid1's live PTY and receives exit code.
    let attach_out = client.run_with_stdin(
        &["device", "attach", "argbox", &sid1],
        b"echo REMOTE_ATTACH_OK\nexit 0\n",
    );
    assert!(
        attach_out.status.success(),
        "device attach failed (code {:?}): stderr={}",
        attach_out.status.code(),
        String::from_utf8_lossy(&attach_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&attach_out.stdout).contains("REMOTE_ATTACH_OK"),
        "attach stdout missing marker: {}",
        String::from_utf8_lossy(&attach_out.stdout)
    );

    // 11. `omtc device close --json` closes sid2 and removes it from remote listing.
    let close_out = client.run(&["device", "close", "argbox", &sid2, "--json"]);
    assert!(
        close_out.status.success(),
        "device close failed: {}",
        String::from_utf8_lossy(&close_out.stderr)
    );
    let close_doc: serde_json::Value =
        serde_json::from_slice(&close_out.stdout).expect("valid close json");
    assert_eq!(close_doc["ok"], true);
    assert_eq!(close_doc["closed"], true);
    assert_eq!(close_doc["session_id"], sid2);
    let ls_after = client.run(&["device", "ls", "argbox"]);
    assert!(ls_after.status.success());
    assert!(
        !String::from_utf8_lossy(&ls_after.stdout).contains(&sid2[..8]),
        "closed sid2 still visible: {}",
        String::from_utf8_lossy(&ls_after.stdout)
    );

    // 12. `omtc device rm` removes aliases cleanly (including --json).
    let rm_json = client.run(&["device", "rm", "filebox", "--json"]);
    assert!(rm_json.status.success());
    let rm_doc: serde_json::Value =
        serde_json::from_slice(&rm_json.stdout).expect("valid rm json");
    assert_eq!(rm_doc["ok"], true);
    assert_eq!(rm_doc["removed"], true);
    assert!(client.run(&["device", "rm", "stdinbox"]).status.success());
    let ls_final = client.run(&["device", "ls"]);
    let ls_final_str = String::from_utf8_lossy(&ls_final.stdout);
    assert!(ls_final_str.contains("argbox"));
    assert!(!ls_final_str.contains("filebox"));
    assert!(!ls_final_str.contains("stdinbox"));
}
