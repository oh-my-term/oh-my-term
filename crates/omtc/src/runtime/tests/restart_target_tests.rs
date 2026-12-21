/// A test installation under a HOME of its own: the system shell
/// linked at the launcher slot — a process started from there is, as
/// far as the kernel can tell, a process of this installation's binary —
/// the one-line scripts a stand-in runs by the name of its role, and
/// the environment lock, held while the test judges under this HOME.
struct Installation {
    home: tempfile::TempDir,
    scripts: tempfile::TempDir,
    /// A copy of the system shell, somewhere else: a program that is
    /// this installation's by neither path nor file.
    foreign: tempfile::TempDir,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Retry `Command::spawn` on transient Linux `ETXTBSY` ("Text file busy"):
/// when another test thread forks while a freshly copied executable still
/// had a write fd open, the forked child briefly holds that fd until its
/// own exec completes.
fn spawn_retrying_busy(command: &mut std::process::Command, context: &str) -> std::process::Child {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match command.spawn() {
            Ok(child) => return child,
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(error) => panic!("{context}: {error}"),
        }
    }
}

/// Resolve the system shell once and maintain one read-only copy on a
/// distinct inode next to the test binary (`target/debug/deps/`). Avoids
/// 85+ per-test `bash` probes and 1.4 MiB executable copies (which also
/// opened a per-test Linux `ETXTBSY` race window under parallel test runs).
fn cached_shell_and_foreign() -> &'static (std::path::PathBuf, std::path::PathBuf) {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    static CACHE: std::sync::OnceLock<(std::path::PathBuf, std::path::PathBuf)> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let shell = {
            let mut probe = std::process::Command::new("bash")
                .args(["-c", "read -r __"])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let shell = std::fs::read_link(format!("/proc/{}/exe", probe.id())).unwrap();
            probe.kill().unwrap();
            probe.wait().unwrap();
            shell
        };
        let meta = std::fs::metadata(&shell).unwrap();
        let mut hasher = DefaultHasher::new();
        shell.hash(&mut hasher);
        meta.dev().hash(&mut hasher);
        meta.ino().hash(&mut hasher);
        meta.size().hash(&mut hasher);
        let probe_root = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|p| p.to_path_buf()))
            .expect("test binary parent");
        let foreign_copy = probe_root.join(format!("omt-test-foreign-bash-{:016x}", hasher.finish()));
        if !foreign_copy.exists() {
            let tmp = probe_root.join(format!(
                ".omt-test-foreign-bash-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::copy(&shell, &tmp).unwrap();
            if std::fs::rename(&tmp, &foreign_copy).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        (shell, foreign_copy)
    })
}

impl Installation {
    fn new() -> Self {
        let guard = super::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join(".omt")).unwrap();
        let scripts = tempfile::TempDir::new().unwrap();
        for role in ["pty-holder", "start", "terminal", "takeover"] {
            std::fs::write(scripts.path().join(role), "read -r __\n").unwrap();
        }
        let (shell, foreign_copy) = cached_shell_and_foreign();
        std::os::unix::fs::symlink(shell, home.path().join(".omt").join("omtc-run"))
            .unwrap();
        let foreign = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(foreign_copy, foreign.path().join("bash")).unwrap();
        std::fs::write(foreign.path().join("pty-holder"), "read -r __\n").unwrap();
        std::fs::write(foreign.path().join("start"), "read -r __\n").unwrap();
        Self {
            home,
            scripts,
            foreign,
            _guard: guard,
        }
    }

    fn home(&self) -> std::path::PathBuf {
        self.home.path().to_path_buf()
    }

    /// Judge under this installation's HOME (and no `OMT_DIR`).
    fn with<R>(&self, judge: impl FnOnce() -> R) -> R {
        super::with_test_home(self.home.path().to_str().unwrap(), judge)
    }

    /// A stand-in started from the slot with exactly the `role`'s
    /// command line — `extra` after it, for a test of what is not
    /// exact — keeping its records under `home`. It lives while the
    /// test holds its stdin.
    fn start(&self, role: super::Role, extra: &[&str], home: &std::path::Path) -> StandIn {
        self.start_at(&omt_common::paths::omtc_run_path(), role, extra, home)
    }

    /// [`Installation::start`] from `binary` — a path that is one of the
    /// installation's own.
    fn start_at(
        &self,
        binary: &std::path::Path,
        role: super::Role,
        extra: &[&str],
        home: &std::path::Path,
    ) -> StandIn {
        self.start_in_env(binary, role, extra, home, None)
    }

    /// [`Installation::start_at`] with an `OMT_DIR` in the stand-in's
    /// environment: a launcher may share one while the transport still
    /// keeps its records under `HOME`.
    fn start_with_omt_dir(
        &self,
        role: super::Role,
        extra: &[&str],
        home: &std::path::Path,
        omt_dir: &std::path::Path,
    ) -> StandIn {
        // The binary slot follows `OMT_DIR` too (`omt_common::paths::`
        // `omtc_run_path` is `omt_dir().join("omtc-run")`), so the
        // production layout for this environment puts the slot in
        // `omt_dir`, NOT in `home/.omt`. The stand-in is started from
        // there so its image is one of this installation's files; the
        // TRANSPORT's records still follow `HOME`. Reproducing the
        // production slot here matters for what this test isolates: the
        // moved record directory, not the program's identity. (Started
        // from `home/.omt/omtc-run` instead, the image is outside the
        // slots `OMT_DIR` names and the report would answer Unknown for
        // that reason first.)
        let shell = std::fs::read_link(home.join(".omt").join("omtc-run"))
            .expect("the installation's slot is a link to the shell");
        std::os::unix::fs::symlink(&shell, omt_dir.join("omtc-run"))
            .expect("the OMT_DIR slot can be created");
        self.start_in_env(
            &omt_dir.join("omtc-run"),
            role,
            extra,
            home,
            Some(omt_dir),
        )
    }

    fn start_in_env(
        &self,
        binary: &std::path::Path,
        role: super::Role,
        extra: &[&str],
        home: &std::path::Path,
        omt_dir: Option<&std::path::Path>,
    ) -> StandIn {
        use std::os::unix::ffi::OsStrExt;
        let slot = binary.to_path_buf();
        let line = match role {
            super::Role::Holder => "pty-holder",
            super::Role::Transport | super::Role::SlotWorker => "start",
        };
        let mut command = std::process::Command::new(&slot);
        command
            .arg(line)
            .args(extra)
            .current_dir(self.scripts.path())
            .env("HOME", home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match omt_dir {
            Some(dir) => {
                command.env("OMT_DIR", dir);
            }
            None => {
                command.env_remove("OMT_DIR");
            }
        }
        let child = spawn_retrying_busy(&mut command, "a stand-in started from the slot");
        let stand_in = StandIn(child);
        let expected: Vec<Vec<u8>> = std::iter::once(slot.as_os_str().as_bytes().to_vec())
            .chain(
                std::iter::once(line.as_bytes().to_vec())
                    .chain(extra.iter().map(|arg| arg.as_bytes().to_vec())),
            )
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if argv_of(stand_in.pid()).as_deref() == Some(expected.as_slice()) {
                return stand_in;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in never took its command line ({:?})",
                argv_of(stand_in.pid())
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// A stand-in started from the slot with an ARBITRARY command line
    /// (the first word picks the script the shell runs; `terminal`
    /// blocks on stdin like the role scripts). Used for a command the
    /// dispatcher remaps rather than for a role.
    fn start_command_line(&self, args: &[&str], home: &std::path::Path) -> StandIn {
        use std::os::unix::ffi::OsStrExt;
        let slot = omt_common::paths::omtc_run_path();
        let mut command = std::process::Command::new(&slot);
        command
            .args(args)
            .current_dir(self.scripts.path())
            .env("HOME", home)
            .env_remove("OMT_DIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let stand_in = StandIn(spawn_retrying_busy(
            &mut command,
            "a stand-in started from the slot",
        ));
        let expected: Vec<Vec<u8>> = std::iter::once(slot.as_os_str().as_bytes().to_vec())
            .chain(args.iter().map(|arg| arg.as_bytes().to_vec()))
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if argv_of(stand_in.pid()).as_deref() == Some(expected.as_slice()) {
                return stand_in;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in never took its command line ({:?})",
                argv_of(stand_in.pid())
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// A TRANSPORT-shaped process of ANOTHER program: the system
    /// shell's copy outside this installation, with the transport's
    /// command line — same HOME, same arguments, foreign executable
    ///.
    fn start_foreign_transport(&self) -> StandIn {
        use std::os::unix::ffi::OsStrExt;
        let binary = self.foreign.path().join("bash");
        let mut command = std::process::Command::new(&binary);
        command
            .args(["start", "--resumed"])
            .current_dir(self.foreign.path())
            .env("HOME", self.home())
            .env_remove("OMT_DIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let stand_in = StandIn(spawn_retrying_busy(
            &mut command,
            "foreign transport stand-in",
        ));
        let expected: Vec<Vec<u8>> = std::iter::once(binary.as_os_str().as_bytes().to_vec())
            .chain([b"start".to_vec(), b"--resumed".to_vec()])
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while argv_of(stand_in.pid()).as_deref() != Some(expected.as_slice()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the foreign stand-in never took the transport's command line"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        stand_in
    }

    /// A holder-shaped process of ANOTHER program: the system shell
    /// under the name `omtc`, with the holder's command line — what the
    /// snapshot's role test accepts, and what is not this installation's.
    fn start_shell_holder(&self) -> StandIn {
        let mut command = std::process::Command::new(self.foreign.path().join("bash"));
        command
            .arg("pty-holder")
            .current_dir(self.foreign.path())
            .env("HOME", self.home())
            .env_remove("OMT_DIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let stand_in = StandIn(spawn_retrying_busy(
            &mut command,
            "foreign shell holder stand-in",
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !super::holder_role_holds(stand_in.pid()) {
            assert!(std::time::Instant::now() < deadline, "the shell never took the role");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        stand_in
    }
}

/// `/proc/<pid>/cmdline` as the arguments it records.
fn argv_of(pid: u32) -> Option<Vec<Vec<u8>>> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args = cmdline.strip_suffix(b"\0")?;
    Some(args.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect())
}

/// A FIFO at `path`: opening it for READING without a writer waits, which
/// is what a blocking record open must not do before knowing its type.
fn make_fifo(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a NUL-terminated string owned for the call.
    let created = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
    assert_eq!(
        created,
        0,
        "mkfifo {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
}

/// A stand-in of the installation: alive while the test holds its
/// stdin, gone when dropped.
struct StandIn(std::process::Child);

impl StandIn {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn alive(&self) -> bool {
        super::process_liveness(self.pid()) == super::ProcessLiveness::Alive
    }

    /// Close stdin and wait until the process has EXITED, without
    /// reaping it: the zombie keeps its pid, so the number still belongs
    /// to this child while the test judges it.
    fn exit_without_reaping(&mut self) {
        drop(self.0.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while super::process_liveness(self.pid()) != super::ProcessLiveness::Dead {
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in did not exit after its stdin was closed"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[path = "restart_target_tests/pinning.rs"]
mod pinning;

#[path = "restart_target_tests/observations.rs"]
mod observations;

#[path = "restart_target_tests/readiness.rs"]
mod readiness;

#[path = "restart_target_tests/registration.rs"]
mod registration;

#[path = "restart_target_tests/handles.rs"]
mod handles;
