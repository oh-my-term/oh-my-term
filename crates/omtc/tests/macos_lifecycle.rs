#![cfg(target_os = "macos")]

use omtc_lib::uds_client::process_audit_token;
use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{FileTypeExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Installation {
    home: tempfile::TempDir,
    state: PathBuf,
}

impl Installation {
    fn new() -> Self {
        let home = tempfile::Builder::new().prefix("omt ").tempdir().unwrap();
        let state = home.path().join(".omt");
        fs::create_dir(&state).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_omtc"), state.join("omtc")).unwrap();
        Self { home, state }
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("OMT_DIR", &self.state)
            .env("TMPDIR", self.home.path())
            .env("PATH", &self.state)
            .env("OMT_DISABLE_DEFAULT_DERP", "1")
            .env("USER", "omt-lifecycle-test-no-such-user")
            .current_dir(self.home.path())
            .stdin(Stdio::null());
        cmd
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = self.command(&self.state.join("omtc"));
        cmd.args(args);
        cmd
    }

    fn configure_direct(&self) -> SocketAddr {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        assert_success(self.cli(&["init", "--bootstrap-only"]).output().unwrap());
        assert_success(
            self.cli(&[
                "mode",
                "direct",
                "--listen",
                &address.to_string(),
                "--no-restart",
            ])
            .output()
            .unwrap(),
        );
        address
    }

    fn pid(&self, record: &str) -> Option<u32> {
        fs::read_to_string(self.state.join(record))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn identity(&self, record: &str) -> (u32, [u32; 8]) {
        let pid = self.pid(record).unwrap();
        (pid, process_audit_token(pid).unwrap())
    }

    fn start(&self, program: &str, args: &[&str], record: &str) -> Running {
        let role = args[0];
        let mut child = Running(
            self.command(&self.state.join(program))
                .args(args)
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(12);
        while self.pid(record) != Some(child.0.id())
            || (record == "terminal.pid" && !self.state.join("terminal.version").exists())
            || !self
                .state
                .join("pty.sock")
                .metadata()
                .is_ok_and(|m| m.file_type().is_socket())
        {
            assert!(child.0.try_wait().unwrap().is_none(), "{role} 提前退出");
            assert!(Instant::now() < deadline, "等待 {role} 启动超时");
            std::thread::sleep(Duration::from_millis(30));
        }
        child
    }
}

impl Drop for Installation {
    fn drop(&mut self) {
        if self.pid("terminal.pid").is_some() || self.pid("pty-holder.pid").is_some() {
            let _ = self.cli(&["stop", "-y"]).output();
        }
    }
}

struct Running(Child);

impl Running {
    fn ended_by(&mut self, mut command: Command) {
        // macOS 上等待父进程回收的子进程仍保有进程号。
        std::thread::scope(|scope| {
            let action = scope.spawn(move || command.output().unwrap());
            while !action.is_finished() && self.0.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_success(action.join().unwrap());
            assert!(self.0.try_wait().unwrap().is_some(), "原进程仍在运行");
        });
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "{:?} {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn replacement_can_restart_then_stop_the_local_installation() {
    let app = Installation::new();
    let address = app.configure_direct();
    let mut holder = app.start("omtc", &["pty-holder"], "pty-holder.pid");
    let replacement = app.state.join("omtc.new");
    fs::copy(env!("CARGO_BIN_EXE_omtc"), &replacement).unwrap();
    fs::rename(replacement, app.state.join("omtc")).unwrap();
    holder.ended_by(app.cli(&["restart", "-y"]));
    assert_ne!(app.pid("pty-holder.pid").unwrap(), holder.0.id());
    let new_holder = app.identity("pty-holder.pid");
    let transport = app.identity("terminal.pid");
    TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
    assert_success(app.cli(&["stop", "-y"]).output().unwrap());
    assert!(!app.state.join("pty-holder.pid").exists());
    assert!(!app.state.join("terminal.pid").exists());
    for (pid, token) in [new_holder, transport] {
        assert_ne!(process_audit_token(pid), Some(token), "进程 {pid} 仍在运行");
    }
    assert!(TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err());
}

#[test]
fn real_holder_and_socket_from_a_different_home_are_left_alone() {
    let app = Installation::new();
    let mut holder = app.start("omtc", &["pty-holder"], "pty-holder.pid");
    let other = Installation::new();
    let record = other.state.join("pty-holder.pid");
    fs::write(&record, holder.0.id().to_string()).unwrap();
    symlink(app.state.join("pty.sock"), other.state.join("pty.sock")).unwrap();
    for verb in ["stop", "restart"] {
        let result = other
            .command(&app.state.join("omtc"))
            .args([verb, "-y"])
            .output()
            .unwrap();
        assert!(!result.status.success(), "{verb} 接受了另一个目录的进程");
        assert_eq!(other.pid("pty-holder.pid"), Some(holder.0.id()));
        assert!(holder.0.try_wait().unwrap().is_none());
        let result = app
            .cli(&[verb, "-y"])
            .env("OMT_DIR", &other.state)
            .output()
            .unwrap();
        assert!(
            !result.status.success(),
            "{verb} 接受了另一个 OMT_DIR 的进程"
        );
        assert_eq!(app.pid("pty-holder.pid"), Some(holder.0.id()));
        assert!(holder.0.try_wait().unwrap().is_none());
    }
    fs::remove_file(record).unwrap();
    holder.ended_by(app.cli(&["stop", "-y"]));
}

#[test]
fn stop_recognizes_a_legacy_worker_without_a_transport_record() {
    let app = Installation::new();
    app.configure_direct();
    fs::copy(env!("CARGO_BIN_EXE_omtc"), app.state.join("omtc-run")).unwrap();
    let mut worker = app.start("omtc-run", &["start"], "terminal.pid");
    let (holder_pid, holder_token) = app.identity("pty-holder.pid");
    fs::rename(app.state.join("terminal.pid"), app.state.join("worker.pid")).unwrap();
    worker.ended_by(app.cli(&["stop", "-y"]));
    assert_ne!(process_audit_token(holder_pid), Some(holder_token));
    assert!(!app.state.join("worker.pid").exists());
    assert!(!app.state.join("pty-holder.pid").exists());
}

#[test]
fn uncertain_legacy_worker_does_not_stop_the_holder() {
    let app = Installation::new();
    let address = app.configure_direct();
    fs::copy(env!("CARGO_BIN_EXE_omtc"), app.state.join("omtc-run")).unwrap();
    let worker = app.start(
        "omtc-run",
        &[
            "start",
            "--direct",
            "--direct",
            "--listen",
            &address.to_string(),
        ],
        "terminal.pid",
    );
    let holder = app.identity("pty-holder.pid");
    let previous = app.identity("terminal.pid");
    fs::rename(app.state.join("terminal.pid"), app.state.join("worker.pid")).unwrap();
    for command in ["stop", "restart"] {
        let result = app.cli(&[command, "-y"]).output().unwrap();
        assert!(
            !result.status.success(),
            "{command} 接受了无法确认的 worker"
        );
        assert!(!app.state.join("terminal.pid").exists());
        assert_eq!(app.identity("worker.pid"), previous);
        assert_eq!(app.identity("pty-holder.pid"), holder);
        TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
    }
    drop(worker);
    fs::remove_file(app.state.join("worker.pid")).unwrap();
    assert_success(app.cli(&["stop", "-y"]).output().unwrap());
}

#[test]
fn holder_with_a_different_socket_peer_is_left_running() {
    let app = Installation::new();
    let other = Installation::new();
    let mut holder = app.start("omtc", &["pty-holder"], "pty-holder.pid");
    let mut peer = other.start("omtc", &["pty-holder"], "pty-holder.pid");
    let socket = app.state.join("pty.sock");
    let saved = app.state.join("pty.saved");
    fs::rename(&socket, &saved).unwrap();
    symlink(other.state.join("pty.sock"), &socket).unwrap();
    let result = app.cli(&["stop", "-y"]).output().unwrap();
    fs::rename(saved, socket).unwrap();
    assert!(!result.status.success());
    assert_eq!(app.pid("pty-holder.pid"), Some(holder.0.id()));
    assert!(holder.0.try_wait().unwrap().is_none());
    assert!(peer.0.try_wait().unwrap().is_none());
    holder.ended_by(app.cli(&["stop", "-y"]));
    peer.ended_by(other.cli(&["stop", "-y"]));
}
