//! issue #16 W3-01: the live-holder branch of `ensure_holder_running`
//! recycles a holder only on EVIDENCE — its listener is gone AND the
//! pid is verifiably this installation's pty-holder — and never acts on
//! a snapshot older than the probe. Codex round 2: the
//! kill goes through a pin on the verified process itself, and without
//! instance evidence it refuses.

use super::decide_stale_holder;
use super::HolderAction::{Keep, Refuse, WaitForStartup};
use super::HolderAction::KillAndRespawn;
use super::HolderIdentity::{Foreign, Ours, Unknown};
use super::HolderProbe::{ListenerGone, NoAnswer, Ready};

/// The file `pid` executes, as the kernel reports it.
#[cfg(target_os = "linux")]
fn binary_of(pid: u32) -> std::path::PathBuf {
    std::fs::read_link(format!("/proc/{pid}/exe")).unwrap()
}

/// [`install_shell_at`] as a SYMLINK to the shell — for stand-ins that
/// run the system shell: the kernel reports that shell's path for them,
/// and the slot resolves to the very same file.
#[cfg(target_os = "linux")]
fn link_shell_at(path: &std::path::Path, within: &std::path::Path, shell: &std::path::Path) {
    assert!(
        path.starts_with(within),
        "refusing to write {} outside the test installation {}",
        path.display(),
        within.display()
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(path);
    std::os::unix::fs::symlink(shell, path).unwrap();
}

/// Put a copy of `shell` at `path`, which MUST lie inside the test's
/// own installation directory `within` — the real `~/.omt` is never
/// touched. Must be called under the env override the test judges in:
/// callers pass the launcher slot as this process sees it right then.
#[cfg(target_os = "linux")]
fn install_shell_at(path: &std::path::Path, within: &std::path::Path, shell: &std::path::Path) {
    assert!(
        path.starts_with(within),
        "refusing to write {} outside the test installation {}",
        path.display(),
        within.display()
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(path);
    std::fs::copy(shell, path).unwrap();
}

/// A child process this test owns, parked on a read from a pipe whose
/// writing end only the test holds: it produces no output and burns no
/// CPU. Dropping it closes the pipe (the child's `read` sees EOF and it
/// exits by itself), then kills and reaps whatever is left — on a failed
/// assertion too, since `Drop` runs while the panic unwinds. If the test
/// process itself dies, the pipe closes with it and the child exits.
#[cfg(target_os = "linux")]
struct ParkedChild {
    pipe: Option<std::process::ChildStdin>,
    child: std::process::Child,
    /// Kept alive as long as the child: its script must still exist
    /// when the child gets around to opening it.
    _script_dir: Option<tempfile::TempDir>,
}

#[cfg(target_os = "linux")]
impl ParkedChild {
    fn spawn(command: std::process::Command) -> Self {
        Self::spawn_with_script_dir(command, None)
    }

    fn spawn_with_script_dir(
        mut command: std::process::Command,
        script_dir: Option<tempfile::TempDir>,
    ) -> Self {
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = Self::spawn_retrying_busy(&mut command);
        let pipe = child.stdin.take().unwrap();
        Self {
            pipe: Some(pipe),
            child,
            _script_dir: script_dir,
        }
    }

    /// `command.spawn()`, tried again for a while when the stand-in is
    /// "busy" (`ETXTBSY`).
    /// A stand-in is a copy of the shell, and the copy is written by
    /// another test of this process (`install_shell_at`). While that
    /// write handle is open, any thread that forks a child hands the
    /// child a copy of its descriptor table — the handle included; it
    /// goes away only when that child reaches its exec. Until then
    /// exec'ing the stand-in is refused with ETXTBSY, although whoever
    /// wrote it has long closed the handle. Under a loaded machine the
    /// fork-to-exec window of a detached child stretches, and that is
    /// how `a_holder_of_this_installations_binary_stays_ours_across_an_
    /// upgrade` failed once in twenty full runs (issue #16, codex round
    /// 7; reproduced with a stand-alone probe). The refusal is over by
    /// itself within milliseconds, so wait a little and try again.
    fn spawn_retrying_busy(command: &mut std::process::Command) -> std::process::Child {

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match command.spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => return other.unwrap(),
            }
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// What the kernel says about `pid` right now: `None` once no such
    /// process exists any more (neither alive nor a zombie).
    fn proc_stat(pid: u32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
    }

    /// Whether `pid` has exited: no process left, or a zombie that only
    /// waits to be reaped.
    fn has_exited(pid: u32) -> bool {
        match Self::proc_stat(pid) {
            None => true,
            Some(stat) => {
                stat.rsplit_once(')')
                    .and_then(|(_, after)| after.trim_start().chars().next())
                    == Some('Z')
            }
        }
    }

    /// The command line the kernel records for the child right now
    /// ([`proc_argv`]).
    fn argv(&self) -> Option<Vec<Vec<u8>>> {
        proc_argv(self.pid())
    }

    /// Wait up to 5 s for the child to exec into EXACTLY `argv`. A
    /// stand-in started through a shell has to exec(2) into its final
    /// program first; until then `/proc/<pid>/cmdline` shows the
    /// shell's, and how long that takes is up to the scheduler. Never a
    /// spin: 20 ms between looks, a fixed deadline, and an early end
    /// once the child is gone (issue #16, codex round 4: a loop that
    /// looked 250 times without sleeping passed or failed by luck).
    fn wait_for_argv(&self, argv: &[&[u8]]) -> Result<(), String> {
        self.wait_for_argv_within(argv, std::time::Duration::from_secs(5))
    }

    fn wait_for_argv_within(
        &self,
        argv: &[&[u8]],
        limit: std::time::Duration,
    ) -> Result<(), String> {
        let deadline = std::time::Instant::now() + limit;
        loop {
            let seen = self.argv();
            let took_argv = seen
                .as_deref()
                .is_some_and(|seen| seen.iter().map(Vec::as_slice).eq(argv.iter().copied()));
            if took_argv {
                return Ok(());
            }
            let seen = match seen {
                Some(seen) => Self::shown(&seen.iter().map(Vec::as_slice).collect::<Vec<_>>()),
                None => "<nothing recorded>".to_string(),
            };
            if ParkedChild::has_exited(self.pid()) {
                return Err(format!(
                    "the child exited before it took the argv `{}`; last seen `{seen}`",
                    Self::shown(argv)
                ));
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "the limit passed without the child taking the argv `{}`; last seen \
                     `{seen}`",
                    Self::shown(argv)
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// A command line for a message: the arguments, space-separated.
    fn shown(argv: &[&[u8]]) -> String {
        argv.iter()
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Close the pipe, kill and reap; report how the process ended.
    fn reap(&mut self) -> std::process::ExitStatus {
        self.pipe.take();
        let _ = self.child.kill();
        self.child.wait().unwrap()
    }
}

#[cfg(target_os = "linux")]
impl Drop for ParkedChild {
    fn drop(&mut self) {
        self.pipe.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A stand-in pty-holder: a process whose argv is exactly `omtc
/// pty-holder` — what `is_holder_running` matches on Linux — running a
/// one-line script that blocks on `read` until the test.s pipe closes.
/// `home` is the home dir it reports, i.e. which holder instance it
/// belongs to (see `holder_record_dir_of`).
#[cfg(target_os = "linux")]
fn fake_holder(home: &std::path::Path) -> ParkedChild {
    fake_holder_in(home, &[])
}

/// [`fake_holder`] with more environment of its own (e.g. `OMT_DIR`).
#[cfg(target_os = "linux")]
fn fake_holder_in(home: &std::path::Path, env: &[(&str, &str)]) -> ParkedChild {
    let script_dir = stand_in_script();
    let mut command = std::process::Command::new("bash");
    command
        .args(["-c", "exec -a omtc bash pty-holder"])
        .current_dir(script_dir.path())
        .env("HOME", home);
    for (key, value) in env {
        command.env(key, value);
    }
    park_and_wait_for_argv(command, Some(script_dir), &[b"omtc", b"pty-holder"])
}

/// A stand-in started as `<binary> pty-holder` straight from `binary`:
/// the command line is exactly one argument long, and the kernel
/// reports `binary` as the executable.
#[cfg(target_os = "linux")]
fn fake_holder_from(binary: &std::path::Path, home: &std::path::Path) -> ParkedChild {
    use std::os::unix::ffi::OsStrExt;
    let script_dir = stand_in_script();
    let mut command = std::process::Command::new(binary);
    command
        .arg("pty-holder")
        .current_dir(script_dir.path())
        .env("HOME", home);
    park_and_wait_for_argv(
        command,
        Some(script_dir),
        &[binary.as_os_str().as_bytes(), b"pty-holder"],
    )
}

/// The one-line script every stand-in runs: a single `read`, which
/// blocks on the test's pipe.
#[cfg(target_os = "linux")]
fn stand_in_script() -> tempfile::TempDir {
    let scripts = tempfile::TempDir::new().unwrap();
    std::fs::write(scripts.path().join("pty-holder"), "read -r __\n").unwrap();
    scripts
}

/// `/proc/<pid>/cmdline` as the arguments it records: NUL-separated,
/// the last one NUL-terminated. `None` when it cannot be read or
/// records nothing (the process is gone).
#[cfg(target_os = "linux")]
fn proc_argv(pid: u32) -> Option<Vec<Vec<u8>>> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args = cmdline.strip_suffix(b"\0")?;
    Some(args.split(|b| *b == 0).map(<[u8]>::to_vec).collect())
}

#[cfg(target_os = "linux")]
fn park_and_wait_for_argv(
    command: std::process::Command,
    script_dir: Option<tempfile::TempDir>,
    argv: &[&[u8]],
) -> ParkedChild {
    // A stand-in started through a shell has to exec(2) into its final
    // program first: wait for the command line to be the expected one
    // before anything is judged on it.
    let child = ParkedChild::spawn_with_script_dir(command, script_dir);
    child.wait_for_argv(argv).unwrap();
    child
}

/// issue #16, codex round 6 (P2): `omtc upgrade --restart-holder` with
/// only a holder running must end with a NEW holder whose records are
/// the new one's — not with none. The start takes the binary it is
/// given (the installed one, not the upgrader's own `current_exe`),
/// waits for the endpoint, and answers with the pid the record names.
/// Answer every probe of `listener` with one `list_result` — for as
/// long as the test runs (the endpoint is probed on both sides of a
/// record read now, so one answer is not enough).
#[cfg(target_os = "linux")]
fn serve_lists_forever(listener: std::os::unix::net::UnixListener) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut list = String::new();
            std::io::BufRead::read_line(&mut reader, &mut list).ok();
            std::io::Write::write_all(
                &mut writer,
                b"{\"type\":\"list_result\",\"sessions\":[]}\n",
            )
            .ok();
        }
    });
}

/// The spawn hook of [`HolderHooks`] as the tests read it: a counter
/// that fails every start, so nothing is ever really launched.
#[cfg(target_os = "linux")]
mod spawns {

    use std::cell::Cell;
    use std::rc::Rc;

    pub(super) fn zero() -> Rc<Cell<usize>> {
        Rc::new(Cell::new(0))
    }

    pub(super) fn counting(counter: Rc<Cell<usize>>) -> super::super::SpawnHolder {
        Box::new(move |_, _| {
            counter.set(counter.get() + 1);
            Err("started (not really)".to_string())
        })
    }
}

/// The two effects older tests stand in for (spawn, terminate), with
/// the other two effects of [`super::HolderHooks`] stood in for as
/// well: a sweep that kills nothing and a process listing that finds
/// nothing. Tests that need to COUNT those pass them in
/// [`counted_hooks`].
#[cfg(target_os = "linux")]
fn test_hooks(spawn: super::SpawnHolder, terminate: super::EndHolder) -> super::HolderHooks {
    counted_hooks(spawn, terminate, std::rc::Rc::default(), std::rc::Rc::default(), Box::new(Vec::new))
}

/// How many times a start swept orphans / listed candidates (shared by
/// a test and the hooks it hands to the start).
#[cfg(target_os = "linux")]
type Count = std::rc::Rc<std::cell::Cell<usize>>;

/// [`super::HolderHooks`] with every effect observable: the sweep adds
/// one to `sweeps`, the candidate listing adds one to `listings` and
/// answers what `candidates` says (a plain list — an empty one reads as
/// "looked, none"), nothing is ever killed. Tests that state the other
/// answers of the listing pass them to [`counted_hooks_with_listing`].
#[cfg(target_os = "linux")]
fn counted_hooks(
    spawn: super::SpawnHolder,
    terminate: super::EndHolder,
    sweeps: Count,
    listings: Count,
    candidates: Box<dyn FnOnce() -> Vec<u32>>,
) -> super::HolderHooks {
    counted_hooks_with_listing(
        spawn,
        terminate,
        sweeps,
        listings,
        Box::new(move || {
            let found = candidates();
            if found.is_empty() {
                super::UnrecordedHolders::None
            } else {
                super::UnrecordedHolders::Found(found)
            }
        }),
    )
}

/// [`counted_hooks`] with the listing's full answer supplied — "could
/// not look" and "cannot look here" included.
#[cfg(target_os = "linux")]
fn counted_hooks_with_listing(
    spawn: super::SpawnHolder,
    terminate: super::EndHolder,
    sweeps: Count,
    listings: Count,
    candidates: Box<dyn FnOnce() -> super::UnrecordedHolders>,
) -> super::HolderHooks {
    super::HolderHooks {
        spawn,
        sweep: Box::new(move || sweeps.set(sweeps.get() + 1)),
        candidates: Box::new(move || {
            listings.set(listings.get() + 1);
            candidates()
        }),
        terminate,
    }
}

/// What ONE start under a policy DID, with every effect stood in for
/// and counted. For a test that reaches the
/// policy from outside this module — the takeover arguments the upgrade
/// really handed its transport — and wants the effects, not the words.
/// Runs under the caller's HOME (hold `TEST_ENV_LOCK`). The candidate
/// listing is the real one; nothing is ever really started or ended.
#[cfg(target_os = "linux")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartEffects {
    pub(crate) sweeps: usize,
    pub(crate) endings: usize,
    pub(crate) spawns: usize,
}

#[cfg(target_os = "linux")]
pub(crate) fn start_effects(
    policy: super::HolderPolicy,
) -> (StartEffects, Result<(), String>) {
    use std::cell::Cell;
    use std::rc::Rc;
    let sweeps = Rc::new(Cell::new(0usize));
    let endings = Rc::new(Cell::new(0usize));
    let spawns = Rc::new(Cell::new(0usize));
    let (counted_endings, counted_spawns) = (endings.clone(), spawns.clone());
    let hooks = counted_hooks_with_listing(
        Box::new(move |_, _| {
            counted_spawns.set(counted_spawns.get() + 1);
            Err("started (not really)".to_string())
        }),
        Box::new(move |_, _| {
            counted_endings.set(counted_endings.get() + 1);
            Err("stood in for: did not end".to_string())
        }),
        sweeps.clone(),
        Rc::default(),
        Box::new(super::holder_candidates),
    );
    let result = super::ensure_according_to(policy, hooks);
    (
        StartEffects {
            sweeps: sweeps.get(),
            endings: endings.get(),
            spawns: spawns.get(),
        },
        result,
    )
}

/// Back-date a record past the startup grace, so the verdict does not
/// wait for it.
#[cfg(target_os = "linux")]
fn age_record(record: &std::path::Path) {

    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(record)
        .unwrap();
    file.set_modified(
        std::time::SystemTime::now() - std::time::Duration::from_secs(60),
    )
    .unwrap();
}

/// A pipe as two owned fds. Its reading end is to `poll` what a pidfd
/// is: readable once something was written or the writing end closed,
/// silent otherwise.
#[cfg(target_os = "linux")]
fn pipe() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    use std::os::fd::FromRawFd;
    let mut fds = [0 as libc::c_int; 2];
    let made = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(made, 0, "pipe(2): {}", std::io::Error::last_os_error());
    unsafe {
        (
            std::os::fd::OwnedFd::from_raw_fd(fds[0]),
            std::os::fd::OwnedFd::from_raw_fd(fds[1]),
        )
    }
}

/// A do-nothing handler for SIGUSR1 that does NOT make the syscalls it
/// interrupts resume (`SA_RESTART` unset): a `poll` it interrupts fails
/// with `EINTR`. The previous disposition is put back on drop.
#[cfg(target_os = "linux")]
struct NoRestartHandler(libc::sigaction);

#[cfg(target_os = "linux")]
impl NoRestartHandler {
    fn install() -> Self {
        extern "C" fn nothing(_: libc::c_int) {}
        let mut fresh: libc::sigaction = unsafe { std::mem::zeroed() };
        fresh.sa_sigaction = nothing as extern "C" fn(libc::c_int) as usize;
        fresh.sa_flags = 0;
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        let installed = unsafe {
            libc::sigemptyset(&mut fresh.sa_mask);
            libc::sigaction(libc::SIGUSR1, &fresh, &mut previous)
        };
        assert_eq!(installed, 0, "{}", std::io::Error::last_os_error());
        Self(previous)
    }
}

#[cfg(target_os = "linux")]
impl Drop for NoRestartHandler {
    fn drop(&mut self) {
        unsafe { libc::sigaction(libc::SIGUSR1, &self.0, std::ptr::null_mut()) };
    }
}

/// Sends SIGUSR1 to the thread that created it, `count` times, `every`
/// apart — to a thread blocked in a syscall, each one interrupts it.
/// `finish` waits for the last one; so does drop.
#[cfg(target_os = "linux")]
struct Interrupter(Option<std::thread::JoinHandle<()>>);

#[cfg(target_os = "linux")]
impl Interrupter {
    fn start(count: u32, every: std::time::Duration) -> Self {
        // musl uses a pointer for pthread_t. Drop joins the sender before the target exits.
        let target = unsafe { libc::pthread_self() } as usize;
        Self(Some(std::thread::spawn(move || {
            for _ in 0..count {
                std::thread::sleep(every);
                unsafe { libc::pthread_kill(target as libc::pthread_t, libc::SIGUSR1) };
            }
        })))
    }

    fn finish(&mut self) {
        if let Some(poker) = self.0.take() {
            let _ = poker.join();
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Interrupter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[path = "stale_holder_tests/identity.rs"]
mod identity;

#[path = "stale_holder_tests/registration.rs"]
mod registration;

#[path = "stale_holder_tests/startup.rs"]
mod startup;

#[path = "stale_holder_tests/ownership.rs"]
mod ownership;

#[path = "stale_holder_tests/timeouts.rs"]
mod timeouts;
