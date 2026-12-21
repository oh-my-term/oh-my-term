use omtc_lib::holder;

use crate::crash_report::record_terminal_crash;
use crate::holder_seat::{SeatError, SeatLock};
use crate::runtime::is_holder_running;

/// How long the holder waits for its seat: a start that spawned it holds the
/// seat as a lease and gives it up the moment this process exists, so
/// "held" here is over in milliseconds — unless another holder of this
/// installation really is running.
const SEAT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

// ---------------------------------------------------------------------------
// pty-holder
// ---------------------------------------------------------------------------

pub(crate) fn cmd_pty_holder() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        // Reset SIGCHLD to default — the transport sets SIG_IGN so its children
        // (including us) are auto-reaped, but we need to wait() on PTY children.
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
    #[cfg(windows)]
    unsafe {
        // Detach from any inherited console so ConPTY children get a clean
        // pseudo-console without conflicting with the parent's console state.
        windows_sys::Win32::System::Console::FreeConsole();
    }

    // The holder's seat first (issue #16, codex round 9): one holder of this
    // installation at a time, by the kernel's leave. A holder of this build
    // holds it until the process ends, whatever ends it, and takes it before
    // it writes a record or touches the socket — so no two of them ever
    // race for either. Held: another is running (or is just starting);
    // nothing is written here and the process ends. A holder of a previous
    // build never takes the seat: whether one is running is the record's
    // question below, as it always was.
    let seat = match SeatLock::prepare()
        .map_err(SeatError::Unavailable)
        .and_then(|()| SeatLock::take_waiting(SEAT_WAIT))
    {
        Ok(seat) => seat,
        Err(SeatError::Held) => {
            eprintln!("error: pty holder already running (another pty-holder of this installation holds the seat)");
            std::process::exit(1);
        }
        Err(SeatError::Unavailable(why)) => {
            // Ownership cannot be established, so nothing is published
            // (issue #16, codex round 10, finding 1): the record and the
            // endpoint are what a second starter looks at before either has
            // written anything, and they cannot stand in for the seat.
            eprintln!(
                "error: the pty holder's seat could not be taken ({why}); it is not known \
                 whether another holder of this installation is running, so this one wrote \
                 nothing and ends"
            );
            std::process::exit(1);
        }
    };
    if let Some(pid) = is_holder_running() {
        eprintln!("error: pty holder already running (pid {})", pid);
        std::process::exit(1);
    }

    let pid_path = holder::holder_pid_path();
    let _ = std::fs::write(&pid_path, std::process::id().to_string());
    // Write the holder runtime contract version so upgrades can tell when the
    // running pty-holder must be restarted to pick up new behavior.
    let ver_path = holder::holder_version_path();
    let _ = std::fs::write(&ver_path, omt_common::version::HOLDER);

    let sock_path = holder::holder_socket_path();
    let mut h = holder::PtyHolder::new(&sock_path.to_string_lossy());
    // Device-side alive-session cap. The spawning transport injects
    // OMT_MAX_ALIVE_SESSIONS from ITS config snapshot so both create gates
    // agree even when client.conf could not be persisted (unwritable home,
    // env-derived overrides); absent env → read from client.conf once at
    // holder startup (0 = unlimited; missing file/parse failure = default).
    // The holder snapshot is authoritative until restart — see
    // `PtyHolder::set_max_alive_sessions`.
    let cap = std::env::var("OMT_MAX_ALIVE_SESSIONS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| {
            omtc_lib::config::ClientConfig::load(
                &omtc_lib::config::ClientConfig::default_config_path(),
            )
            .ok()
            .map(|cfg| cfg.effective_max_alive_sessions())
        })
        .unwrap_or(omtc_lib::config::DEFAULT_MAX_ALIVE_SESSIONS);
    h.set_max_alive_sessions(cap);

    // Last-page cache policy (feature train 2026-10): read client.conf
    // once at holder startup (missing file/parse failure = documented
    // defaults). The cache root is the ~/.omt dir next to this socket.
    {
        let cfg = omtc_lib::config::ClientConfig::load(
            &omtc_lib::config::ClientConfig::default_config_path(),
        );
        let (policy, style) = match cfg {
            Ok(cfg) => (
                cfg.effective_last_page_policy(),
                cfg.effective_snapshot_style_mode(),
            ),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "last-page: client.conf unreadable; using documented defaults"
                );
                (
                    omtc_lib::last_page::LastPagePolicy::default(),
                    omtc_lib::config::SnapshotStyleMode::Visible,
                )
            }
        };
        let dir = omtc_lib::config::ClientConfig::default_config_path()
            .parent()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        tracing::info!(
            enabled = policy.enabled,
            debounce_secs = policy.debounce.as_secs(),
            max_staleness_secs = policy.max_staleness.as_secs(),
            ttl_days = policy.ttl.as_secs() / 86_400,
            "last-page: cache policy loaded"
        );
        h.configure_last_page(policy, dir, style);
    }

    // Signal handler — use the holder's own done flag so run() sees it.
    let h_done = h.done_flag();
    let h_done2 = h_done.clone();
    let sock_clone = sock_path.to_string_lossy().to_string();
    ctrlc_handler(move || {
        // Don't use tracing here — if another thread holds the subscriber
        // lock when the signal fires, tracing::info! would deadlock.
        let _ = std::io::Write::write_all(&mut std::io::stderr(), b"PTY holder shutting down...\n");
        h_done2.store(true, std::sync::atomic::Ordering::Relaxed);
        // Unblock accept
        #[cfg(unix)]
        {
            let _ = std::os::unix::net::UnixStream::connect(&sock_clone);
        }
        #[cfg(windows)]
        {
            let port_path = std::path::Path::new(&sock_clone).with_extension("port");
            if let Ok(content) = std::fs::read_to_string(&port_path) {
                // Port file format: "port\ntoken" — first line is the port.
                if let Some(Ok(port)) = content.lines().next().map(|l| l.trim().parse::<u16>()) {
                    let _ = std::net::TcpStream::connect(format!("127.0.0.1:{}", port));
                }
            }
        }
    });

    tracing::info!(
        "PTY holder starting on {} (pid {})",
        sock_path.display(),
        std::process::id()
    );

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("holder runtime");
    let sessions = std::sync::Arc::new(crate::holder_sessions::Sessions::new(runtime.handle().clone(), cap));
    h.set_session_service(sessions.clone());
    if let Err(e) = h.run()
        && !h_done.load(std::sync::atomic::Ordering::Relaxed)
    {
        tracing::error!("PTY holder error: {}", e);
        record_terminal_crash("pty-holder", &format!("PTY holder error: {e}"), None);
    }

    runtime.block_on(sessions.shutdown());
    // Exit cleanup only for what is still this holder's own (issue #16,
    // codex round 9, finding 5). The record and the endpoint are removed
    // only while the record still names this process AND this process
    // still holds the seat: a record that names another process is a
    // successor's — one that registered while this holder was ending — and
    // the endpoint at the path may be that successor's.
    let still_mine = true;
    let pid_path_to_check = pid_path.clone();
    h.set_endpoint_owner_check(move || {
        still_mine && record_names(&pid_path_to_check, std::process::id())
    });
    h.stop();
    if still_mine && record_names(&pid_path, std::process::id()) {
        let _ = std::fs::remove_file(&pid_path);
    }
    // The seat is given up only here, after the holder's own exit cleanup.
    // A holder that ends another way (TERM, KILL, a crash) has it taken
    // back by the kernel at that moment.
    drop(seat);
}

/// Whether the record at `path` names `pid` (whitespace aside).
fn record_names(path: &std::path::Path, pid: u32) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .is_some_and(|text| text.trim().parse::<u32>().ok() == Some(pid))
}

#[cfg(unix)]
fn ctrlc_handler(f: impl Fn() + Send + 'static) {
    // Self-pipe trick: signal handler writes to pipe, watcher thread blocks
    // on read.  More reliable than polling an AtomicBool — avoids races with
    // daemon-style process spawning and SA_RESTART.
    let (read_fd, write_fd) = {
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe() failed");
        unsafe { libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK) };
        (fds[0], fds[1])
    };

    static mut WRITE_FD: i32 = -1;
    unsafe {
        WRITE_FD = write_fd;
    }

    extern "C" fn handler(_: libc::c_int) {
        unsafe {
            libc::write(WRITE_FD, b"1".as_ptr() as *const libc::c_void, 1);
        }
    }

    unsafe {
        libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
    }

    std::thread::spawn(move || {
        let mut buf = [0u8; 1];
        let _ = unsafe { libc::read(read_fd, buf.as_mut_ptr() as *mut libc::c_void, 1) };
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        f();
    });
}

#[cfg(windows)]
fn ctrlc_handler(f: impl Fn() + Send + Sync + 'static) {
    use std::sync::OnceLock;
    static HANDLER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
    HANDLER.set(Box::new(f)).ok();

    unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
        if let Some(f) = HANDLER.get() {
            f();
        }
        1 // TRUE = handled
    }
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(handler), 1);
    }
}

/// The holder's exit, read off the directory it keeps (issue #16, codex
/// round 9, finding 5). The real `cmd_pty_holder` runs in a child test
/// process under a HOME of the test's own — never the user's `~/.omt`.
#[cfg(all(test, target_os = "linux"))]
mod exit_tests {
    use super::*;

    /// The holder itself, in a process of its own. Run with
    /// `OMT_TEST_HOLDER_CHILD` set by the tests below; without it there is
    /// nothing to do.
    #[test]
    fn holder_exit_helper() {
        if std::env::var_os("OMT_TEST_HOLDER_CHILD").is_some() {
            cmd_pty_holder();
        }
    }

    const SECONDS: std::time::Duration = std::time::Duration::from_secs(20);

    /// A HOME of the test's own, and what a holder under it left: its
    /// records and endpoint are `home/.omt/…`.
    struct World(tempfile::TempDir);

    impl World {
        fn new(prepare: impl FnOnce(&std::path::Path)) -> Self {
            let home = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(home.path().join(".omt")).unwrap();
            prepare(home.path());
            Self(home)
        }

        fn with_home<T>(&self, read: impl FnOnce() -> T) -> T {
            let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
            temp_env::with_vars(
                [
                    ("HOME", Some(self.0.path().to_str().unwrap())),
                    ("OMT_DIR", None),
                ],
                read,
            )
        }

        /// The holder's record and its endpoint, where this HOME keeps them.
        fn paths(&self) -> (std::path::PathBuf, std::path::PathBuf) {
            self.with_home(|| (holder::holder_pid_path(), holder::holder_socket_path()))
        }

        /// Whether the seat of this HOME is free.
        fn seat_is_free(&self) -> bool {
            self.with_home(|| SeatLock::try_take().is_ok())
        }

        /// Start the real holder under this HOME.
        fn start_holder(&self) -> Running {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "cmd_pty_holder::exit_tests::holder_exit_helper",
                    "--nocapture",
                ])
                .env_clear()
                .env("HOME", self.0.path())
                .env("OMT_TEST_HOLDER_CHILD", "1")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = command.spawn().expect("the holder, in a process of its own");
            Running {
                said: Some([
                    drain(Box::new(child.stdout.take().unwrap())),
                    drain(Box::new(child.stderr.take().unwrap())),
                ]),
                child,
            }
        }
    }

    fn drain(pipe: Box<dyn std::io::Read + Send>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut pipe = pipe;
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    }

    /// A holder running in a child process, its output being collected.
    struct Running {
        child: std::process::Child,
        said: Option<[std::thread::JoinHandle<Vec<u8>>; 2]>,
    }

    impl Running {
        fn pid(&self) -> u32 {
            self.child.id()
        }

        /// Wait until the holder's endpoint is there and its record names it.
        fn wait_registered(&mut self, world: &World) {
            let (pid, socket) = world.paths();
            let deadline = std::time::Instant::now() + SECONDS;
            loop {
                if socket.exists() && record_names(&pid, self.pid()) {
                    return;
                }
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "the holder ended before it registered:\n{}",
                    self.take_said()
                );
                assert!(
                    std::time::Instant::now() < deadline,
                    "the holder did not register within {SECONDS:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        /// Wait for the holder to end on its own (it refused to run).
        fn wait_ended(&mut self) -> Option<i32> {
            let deadline = std::time::Instant::now() + SECONDS;
            loop {
                match self.child.try_wait() {
                    Ok(Some(status)) => return status.code(),
                    Ok(None) if std::time::Instant::now() >= deadline => {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        panic!("the holder did not end within {SECONDS:?}");
                    }
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                    Err(error) => panic!("waiting for the holder: {error}"),
                }
            }
        }

        /// Ask the holder to end (TERM, as `omtc restart` does) and wait for it.
        fn end(&mut self) -> Option<i32> {
            assert_eq!(
                unsafe { libc::kill(self.pid() as libc::pid_t, libc::SIGTERM) },
                0,
                "TERM to the holder"
            );
            self.wait_ended()
        }

        /// What the holder said, once it has ended.
        fn take_said(&mut self) -> String {
            self.said.take().unwrap_or_else(|| [
                std::thread::spawn(Vec::new),
                std::thread::spawn(Vec::new),
            ]).into_iter()
            .map(|thread| String::from_utf8_lossy(&thread.join().unwrap()).into_owned())
            .collect::<Vec<_>>()
            .join("\n")
        }
    }

    /// A holder that ends as asked takes its own record and endpoint with
    /// it, and its seat is free again.
    #[test]
    fn a_holder_that_ends_takes_its_own_record_and_endpoint_with_it() {
        let world = World::new(|_| {});
        let mut holder = world.start_holder();
        holder.wait_registered(&world);
        let (pid, socket) = world.paths();
        assert!(!world.seat_is_free(), "held while the holder runs");
        let code = holder.end();
        let said = holder.take_said();
        assert_eq!(code, Some(0), "{said}");
        assert!(!pid.exists(), "its record went with it");
        assert!(!socket.exists(), "and its endpoint");
        assert!(world.seat_is_free(), "the seat is free again");
    }

    /// A record that names ANOTHER process by the time the holder ends is
    /// that process's: it stays, and so does the endpoint — it may be that
    /// successor's. (The holder used to remove both whatever the record
    /// said.)
    #[test]
    fn a_record_naming_another_process_stays_when_the_holder_ends() {
        let world = World::new(|_| {});
        let mut holder = world.start_holder();
        holder.wait_registered(&world);
        let (pid, socket) = world.paths();
        std::fs::write(&pid, "999999\n").unwrap();
        let code = holder.end();
        let said = holder.take_said();
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(
            std::fs::read_to_string(&pid).unwrap(),
            "999999\n",
            "another process's record is not removed"
        );
        assert!(socket.exists(), "the endpoint is left alone with the record");
        assert!(world.seat_is_free(), "the seat is free again");
    }

    /// No seat to take — the lock's path is taken by a directory, so whether
    /// another holder runs cannot be told: the holder writes NOTHING and
    /// ends with an error (issue #16, codex round 10, finding 1). It used to
    /// run without the seat, and its record and endpoint were exactly what a
    /// second starter took for "nothing is running".
    #[test]
    fn a_holder_that_cannot_take_its_seat_writes_nothing_and_ends() {
        let world = World::new(|home| {
            std::fs::create_dir(home.join(".omt").join("pty-holder.lock")).unwrap();
        });
        let mut holder = world.start_holder();
        let code = holder.wait_ended();
        let said = holder.take_said();
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("seat could not be taken"), "{said}");
        let (pid, socket) = world.paths();
        assert!(!pid.exists(), "no record was published");
        assert!(!socket.exists(), "and no endpoint");
    }

    /// A second holder of the installation finds the seat taken, says so,
    /// and writes nothing.
    #[test]
    fn a_second_holder_finds_the_seat_taken_and_writes_nothing() {
        let world = World::new(|_| {});
        let mut first = world.start_holder();
        first.wait_registered(&world);
        let (pid, socket) = world.paths();
        let mut second = world.start_holder();
        let code = second.wait_ended();
        let said = second.take_said();
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("already running"), "{said}");
        assert!(record_names(&pid, first.pid()), "the first holder's record is as it was");
        assert!(socket.exists(), "and its endpoint");
        let code = first.end();
        let said = first.take_said();
        assert_eq!(code, Some(0), "{said}");
    }
}
