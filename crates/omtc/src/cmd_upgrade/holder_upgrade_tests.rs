use super::HolderUpgradeDecision::{Keep, KeepAndLeaveTransport, Nothing, Restart};
use super::decide_holder_upgrade;

mod policy;
mod installed;
mod report;

const UPGRADE_SOURCE: &str = concat!(
    include_str!("../cmd_upgrade.rs"),
    include_str!("install.rs"),
    include_str!("takeover.rs"),
    include_str!("restart.rs"),
);

const MOCK_INSTALLED_OMTC: &str = include_str!("holder_upgrade_tests/mock_omtc.rs");
// Child settings come from process-wide MOCK_* environment variables.
static MOCK_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static INSTALLED_MOCK: std::sync::LazyLock<std::path::PathBuf> =
    std::sync::LazyLock::new(|| compile_mock_omtc(MOCK_INSTALLED_OMTC));

// The test binary's directory permits execution even on systems with noexec /tmp.
fn compile_mock_omtc(source: &str) -> std::path::PathBuf {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    let hash = hasher.finish();
    let probe_root = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|p| p.to_path_buf()))
        .expect("test binary parent");
    let cached_binary = probe_root.join(format!("holder-upgrade-mock-{hash:016x}{}", std::env::consts::EXE_SUFFIX));
    if !cached_binary.exists() {
        let temp = tempfile::Builder::new()
            .prefix("holder-upgrade-probe-")
            .tempdir_in(&probe_root)
            .unwrap();
        let source_path = temp.path().join("mock-omtc.rs");
        let built_binary = temp.path().join("mock-omtc").with_extension(std::env::consts::EXE_EXTENSION);
        std::fs::write(&source_path, source).unwrap();
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let build = std::process::Command::new(rustc)
            .arg(&source_path)
            .args(["-o", built_binary.to_str().expect("binary path utf8")])
            .output()
            .expect("compile mock omtc");
        assert!(
            build.status.success(),
            "compile mock omtc must succeed: status={:?}, stderr={:?}",
            build.status.code(),
            String::from_utf8_lossy(&build.stderr)
        );
        // Atomic rename onto the shared cache path; if another thread/run
        // raced us to the same content-addressed binary, keep theirs.
        let _ = std::fs::rename(&built_binary, &cached_binary);
        assert!(
            cached_binary.exists(),
            "compiled mock omtc must exist at {}",
            cached_binary.display()
        );
    }
    cached_binary
}

/// What the upgrader gets from a stand-in installed binary whose HOLDER
/// is `target` and whose floor is `floor`.
fn plan_from(
    mock: &std::path::Path,
    target: &str,
    floor: &str,
    holder_running: bool,
    recorded: Option<&str>,
    restart: bool,
) -> super::HolderUpgradePlan {
    temp_env::with_vars(
        [("MOCK_TARGET", Some(target)), ("MOCK_FLOOR", Some(floor))],
        || super::holder_upgrade_plan_of(mock, holder_running, recorded, restart),
    )
}

/// The restart in a process of its own, so that its EXIT CODE can be
/// read (issue #16, codex round 8, P2).
/// `the_rebuild_is_judged_by_what_runs_afterwards` runs this test
/// binary with `OMT_TEST_RESTART_SCENARIO` set; without it there is
/// nothing to do.
#[cfg(target_os = "linux")]
#[test]
fn restart_exit_helper() {
    let Ok(scenario) = std::env::var("OMT_TEST_RESTART_SCENARIO") else {
        return;
    };
    let exec = std::path::PathBuf::from(
        std::env::var_os("OMT_TEST_RESTART_EXEC").expect("the installed stand-in is named"),
    );
    // The original snapshots, taken by the upgrader itself: the holder
    // and the transport the records name (none, if one ended on its own
    // before this ran).
    let holder = crate::runtime::holder_snapshot();
    let transport = crate::runtime::daemon_snapshot();
    eprintln!("[helper] {scenario}: snapshot={holder:?} transport={transport:?}");
    let restart_holder = std::env::var("OMT_TEST_RESTART_FLAG")
        .map(|flag| flag != "0")
        .unwrap_or(true);
    let worker = crate::runtime::slot_worker_snapshot();
    eprintln!("[helper] {scenario}: worker={worker:?}");
    if scenario == "answering-unrecorded" {
        let old = holder.as_ref().expect("old holder at snapshot").pid;
        let dir = exec.parent().unwrap();
        std::fs::write(dir.join("handoff"), []).unwrap();
        let mut successor = std::process::Command::new(&exec)
            .args(["internal", "successor", &old.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(dir.join("pty.sock")).is_err() {
            assert!(successor.try_wait().unwrap().is_none(), "successor exited");
            assert!(std::time::Instant::now() < deadline, "successor never listened");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let swap = super::restart_from_snapshots(
        holder,
        transport,
        worker,
        Some("1.9.11"),
        &exec,
        restart_holder,
    );
    eprintln!("[helper] {scenario}: swap={swap:?}");
    super::finish_runtime_swap(swap);
}

#[test]
fn a_worker_record_that_changed_hands_is_not_cleaned() {
    use super::{same_process_instance, worker_record_standing, WorkerRecord};
    let dir = tempfile::TempDir::new().unwrap();
    let record = dir.path().join("worker.pid");
    assert!(matches!(worker_record_standing(&record, 7), WorkerRecord::Gone));
    std::fs::write(&record, "7\n").unwrap();
    assert!(matches!(worker_record_standing(&record, 7), WorkerRecord::NamesIt));
    std::fs::write(&record, "8\n").unwrap();
    assert!(matches!(worker_record_standing(&record, 7), WorkerRecord::Theirs(8)));
    std::fs::write(&record, "not a pid\n").unwrap();
    assert!(matches!(worker_record_standing(&record, 7), WorkerRecord::Unknown(_)));
    std::fs::remove_file(&record).unwrap();
    std::fs::create_dir(&record).unwrap();
    assert!(
        matches!(worker_record_standing(&record, 7), WorkerRecord::Unknown(_)),
        "a record that cannot be read is not one that is gone"
    );

    let snapshot = |pid, instance| crate::runtime::ProcessSnapshot { pid, instance };
    assert!(same_process_instance(&snapshot(9, Some(3)), &snapshot(9, Some(3))));
    assert!(
        !same_process_instance(&snapshot(9, Some(3)), &snapshot(9, Some(4))),
        "a recycled number is not the same process"
    );
    assert!(
        !same_process_instance(&snapshot(9, None), &snapshot(9, None)),
        "None == None proves nothing"
    );
    assert!(!same_process_instance(&snapshot(9, Some(3)), &snapshot(10, Some(3))));

    // The cleanup's own answer (issue #16, codex round 10, finding 6):
    // a record that is not the ended worker's stops the start, and one
    // that is its own is removed.
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let work = tempfile::TempDir::new().unwrap();
    let record = work.path().join("worker.pid");
    temp_env::with_vars(
        [
            ("OMT_DIR", Some(work.path().to_str().unwrap())),
            ("HOME", Some(work.path().to_str().unwrap())),
        ],
        || {
            assert_eq!(crate::runtime::Role::SlotWorker.record_path(), record);
            std::fs::write(&record, "8\n").unwrap();
            let changed = super::clean_worker_record(7).unwrap_err();
            assert!(changed.contains("changed hands"), "{changed}");
            assert_eq!(std::fs::read_to_string(&record).unwrap(), "8\n", "kept, not removed");
            std::fs::write(&record, "not a pid\n").unwrap();
            let unknown = super::clean_worker_record(7).unwrap_err();
            assert!(unknown.contains("cannot be judged"), "{unknown}");
            std::fs::write(&record, "7\n").unwrap();
            super::clean_worker_record(7).expect("its own record is removed");
            assert!(!record.exists(), "removed");
            super::clean_worker_record(7).expect("nothing to remove is fine");
        },
    );
}

/// One scenario's world (issue #16, codex round 8, P2): a HOME of its
/// own with the installed stand-in in the `omtc-run` slot — a holder
/// started from it is verifiably this installation's, like the real
/// one's — the stand-ins, and what the REAL restart, run in a child
/// test process, said and exited with.
#[cfg(target_os = "linux")]
struct Scene {
    home: tempfile::TempDir,
    mock: std::path::PathBuf,
    stand_ins: Vec<std::process::Child>,
    extras: Vec<std::process::Child>,
    code: Option<i32>,
    output: String,
}

#[cfg(target_os = "linux")]
impl Scene {
    fn new() -> Self {
        let home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join(".omt")).unwrap();
        let mock = home.path().join(".omt").join("omtc-run");
        std::fs::copy(&*INSTALLED_MOCK, &mock).unwrap();
        Self {
            home,
            mock,
            stand_ins: Vec::new(),
            extras: Vec::new(),
            code: None,
            output: String::new(),
        }
    }

    /// A process whose command line is exactly `omtc <role>` (`pty-holder`,
    /// `start`), running the one-line `script` from `dir`. It lives
    /// while the test holds its stdin open (`read -r __`), or as long
    /// as the script says — the OLD holder or transport, as far as the
    /// restart can see. It keeps its records under the scene's HOME, as
    /// a process of this installation would (its environment says so).
    fn stand_in(&mut self, dir: &std::path::Path, role: &str, script: &str) -> u32 {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(role), format!("{script}\n")).unwrap();
        let child = std::process::Command::new("bash")
            .args(["-c", &format!("exec -a omtc bash {role}")])
            .current_dir(dir)
            .env("HOME", self.home.path())
            .env_remove("OMT_DIR")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("a holder-shaped stand-in");

        let pid = child.id();
        self.stand_ins.push(child);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !crate::runtime::holder_role_holds(pid)
            && !crate::runtime::transport_role_holds(pid)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "stand-in {pid} never took the holder's command line"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        pid
    }

    /// Wait until the stand-in holder `pid` has registered itself: the
    /// stand-in refuses to start while the record names a live holder,
    /// and the tests write records too.
    fn await_holder(&self, pid: u32) {
        self.await_record_file(pid, "pty-holder.pid");
    }

    /// [`Scene::await_holder`] for the transport's record.
    fn await_transport(&self, pid: u32) {
        self.await_record_file(pid, "terminal.pid");
    }

    fn await_record_file(&self, pid: u32, filename: &str) {
        let path = self.home.path().join(".omt").join(filename);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            != Some(pid)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "stand-in {pid} never registered"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// The holder's records, naming `pid` and recording `version` —
    /// what the old holder left.
    fn install_records(&self, pid: u32, version: &str) {
        std::fs::write(self.home.path().join(".omt").join("pty-holder.pid"), format!("{pid}\n"))
            .unwrap();
        std::fs::write(
            self.home.path().join(".omt").join("pty-holder.version"),
            version,
        )
        .unwrap();
    }

    /// A process of the installed stand-in with a holder's command
    /// line and `knobs` — silent, or yielding, as the scenario needs.
    fn mock_process(&mut self, knobs: &[(&str, &str)]) -> u32 {
        self.mock_role("pty-holder", knobs)
    }

    /// [`Scene::mock_process`] as the transport: the stand-in's `start`,
    /// from the slot, under this HOME.
    fn mock_transport(&mut self, knobs: &[(&str, &str)]) -> u32 {
        self.mock_role("start", knobs)
    }

    fn mock_role(&mut self, role: &str, knobs: &[(&str, &str)]) -> u32 {
        let mut command = std::process::Command::new(&self.mock);
        command
            .args([role])
            .env("HOME", self.home.path())
            .env_remove("OMT_DIR");
        for (key, value) in knobs {
            command.env(key, value);
        }
        // ETXTBSY: the stand-in was copied into this scene a moment ago,
        // and a child forked by another test thread in between still
        // holds the writing handle (std::fs::copy's). The kernel
        // refuses to exec it until that one execs; try again.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let child = loop {
            match command.spawn() {
                Ok(child) => break child,
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(error) => panic!("a process of the installed stand-in: {error}"),
            }
        };
        let pid = child.id();
        self.extras.push(child);
        pid
    }

    /// Run the REAL restart on this world, in a child test process,
    /// and keep what it said and how it ended — with `--restart-holder`.
    fn restart(&mut self, scenario: &str, knobs: &[(&str, String)]) {
        self.restart_with(scenario, knobs, true);
    }

    /// [`Scene::restart`] with the flag spelled out: without it the
    /// installed stand-in is asked for its own plan (`keep`, with a
    /// notice), and the step is a takeover.
    fn restart_with(&mut self, scenario: &str, knobs: &[(&str, String)], restart_holder: bool) {
        use std::io::Read as _;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "cmd_upgrade::holder_upgrade_tests::restart_exit_helper",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", self.home.path())
            .env("OMT_TEST_RESTART_SCENARIO", scenario)
            .env("OMT_TEST_RESTART_EXEC", &self.mock)
            .env(
                "OMT_TEST_RESTART_FLAG",
                if restart_holder { "1" } else { "0" },
            )
            .env("MOCK_TARGET", "9.9.9")
            .env("MOCK_FLOOR", "1.9.11")
            // With the flag: the installed stand-in's plan is always
            // `restart`, whatever it is asked.
            .envs(restart_holder.then_some(("MOCK_ALWAYS_RESTART", "1")))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (key, value) in knobs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("the restart, in a process of its own");
        let drain = |pipe: Box<dyn std::io::Read + Send>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let mut pipe = pipe;
                let _ = pipe.read_to_end(&mut bytes);
                bytes
            })
        };
        let out = drain(Box::new(child.stdout.take().unwrap()));
        let err = drain(Box::new(child.stderr.take().unwrap()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                Err(error) => panic!("waiting for the restart: {error}"),
            }
        };
        self.output = format!(
            "{}{}",
            String::from_utf8_lossy(&out.join().unwrap()),
            String::from_utf8_lossy(&err.join().unwrap())
        );
        self.code = status.and_then(|status| status.code());
        eprintln!("[scene {scenario}] exit={:?}\n{}", self.code, self.output);
        assert!(status.is_some(), "[{scenario}] the restart did not come back:\n{}", self.output);
    }

    /// Read the scene's world in THIS process, under its HOME.
    fn with_home<T>(&self, read: impl FnOnce() -> T) -> T {
        let _guard = crate::runtime::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        temp_env::with_vars(
            [
                ("HOME", Some(self.home.path().to_str().unwrap())),
                ("OMT_DIR", None),
            ],
            read,
        )
    }

    /// The holder the record names now, if it is a live one.
    fn holder_now(&self) -> Option<u32> {
        self.with_home(|| crate::runtime::holder_snapshot().map(|snapshot| snapshot.pid))
    }

    /// The installed stand-in's holders under this scene's HOME —
    /// whoever holds the seat, recorded or not.
    #[cfg(target_os = "linux")]
    fn holders_here(&self) -> Vec<u32> {
        let home = self.home.path().to_path_buf();
        self.with_home(|| stand_in_pids(&self.mock, &home, "pty-holder"))
    }

    fn expect(&self, code: i32, parts: &[&str]) {
        assert_eq!(self.code, Some(code), "exit code; output:\n{}", self.output);
        for part in parts {
            assert!(self.output.contains(part), "{part:?} is missing from:\n{}", self.output);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Scene {
    /// End every stand-in, however the scenario went: the bash ones
    /// (their stdin with them), and every process of the installed
    /// stand-in under this HOME — the holder a detached replacement
    /// or successor left behind is not this test's child.
    fn drop(&mut self) {
        for child in &mut self.stand_ins {
            let _ = child.kill();
            let _ = child.wait();
        }
        for child in &mut self.extras {
            let _ = child.kill();
            let _ = child.wait();
        }
        kill_stand_in_holders(&self.mock, self.home.path());
    }
}

/// The pids of the processes started from `mock` as `omtc <role>`
/// under `home` (by their command line and their environment, as
/// `/proc` reports them) — the stand-ins a scene cannot reach as
/// children: a detached replacement or successor.
#[cfg(target_os = "linux")]
fn stand_in_pids(mock: &std::path::Path, home: &std::path::Path, role: &str) -> Vec<u32> {
    let want_argv = format!("{}\0{role}\0", mock.display()).into_bytes();
    let want_home = format!("HOME={}\0", home.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(argv) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if argv != want_argv && !(role == "pty-holder" && argv == format!("{}\0omtc-holder\0", mock.display()).as_bytes()) {
            continue;
        }
        let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        if environ
            .windows(want_home.len())
            .any(|window| window == want_home.as_bytes())
        {
            found.push(pid);
        }
    }
    found.sort_unstable();
    found
}

/// SIGKILL every process started from `mock` as `omtc pty-holder` or
/// `omtc start` under `home`.
#[cfg(target_os = "linux")]
fn kill_stand_in_holders(mock: &std::path::Path, home: &std::path::Path) {
    for role in ["pty-holder", "start"] {
        for pid in stand_in_pids(mock, home, role) {
            unsafe {
                libc::kill(pid as i32, libc::SIGKILL);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_rebuild_is_judged_by_what_runs_afterwards() {
    use crate::runtime::EndpointHolder;
    let knob = |key: &'static str, value: String| (key, value);

    // The replacement this restart started answers: complete.
    let mut scene = Scene::new();
    let old = scene.mock_process(&[]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    assert_eq!(scene.holder_now(), Some(old), "the record names the old holder");
    scene.restart("ready", &[]);
    scene.expect(0, &["started the new pty-holder from the installed omtc"]);
    assert!(
        !scene.with_home(|| crate::runtime::is_process_running(old)),
        "the old holder was ended:\n{}",
        scene.output
    );
    let now = scene.holder_now().expect("a holder runs after the restart");
    assert_ne!(now, old, "another process than the old one");
    scene.with_home(|| {
        assert_eq!(crate::runtime::endpoint_holder(), EndpointHolder::Named(now));
        assert_eq!(
            crate::runtime::endpoint_holder_is(now),
            Ok(()),
            "and it is verifiably the holder behind the endpoint"
        );
    });
    drop(scene);

    // A holder answers, but the record names no pid: no success is
    // invented from the pid this restart started.
    let mut scene = Scene::new();
    let old = scene.mock_process(&[]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    scene.restart("unrecorded", &[knob("MOCK_HOLDER_RECORD", "not a pid".into())]);
    scene.expect(1, &["runtime was not rebuilt", "names no pid"]);
    assert_eq!(scene.holder_now(), None, "no verifiable holder:\n{}", scene.output);
    drop(scene);

    // The record names a live process that is no holder: not a
    // takeover, whatever number it is.
    let mut scene = Scene::new();
    let old = scene.mock_process(&[]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    let mut plain = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    scene.restart(
        "not-a-holder",
        &[knob("MOCK_HOLDER_RECORD", plain.id().to_string())],
    );
    scene.expect(1, &["runtime was not rebuilt", "is not a live pty-holder"]);
    assert!(
        plain.try_wait().unwrap().is_none(),
        "the process the record named was not touched either:\n{}",
        scene.output
    );
    plain.kill().unwrap();
    let _ = plain.wait();
    drop(scene);

    // The record names a holder of this installation that is NOT the
    // process behind the endpoint: the answering connection says so.
    // (The rebuild itself now refuses to start next to an unrecorded
    // holder-shaped process — issue #16, codex round 10, finding 2; see
    // the next scene — so this verdict is read directly.)
    let mut scene = Scene::new();
    let answerer = scene.mock_process(&[]);
    scene.await_holder(answerer);
    let elsewhere = scene.mock_process(&[("MOCK_HOLDER_SILENT", "1")]);
    scene.install_records(elsewhere, "1.9.11");
    let verdict = scene.with_home(|| super::holder_verdict(Some(answerer), &[]));
    match verdict {
        super::RuntimeSwap::Incomplete(why) if why.contains("answers the endpoint, not pid") => {}
        other => panic!("the record names another holder: {other:?}\n{}", scene.output),
    }
    assert!(
        scene.with_home(|| crate::runtime::is_process_running(elsewhere)),
        "the holder named by the record was not touched either:\n{}",
        scene.output
    );
    drop(scene);

    // An unrecorded holder-shaped process of this instance is next to
    // the holder-only rebuild: the old holder has been ended, but the
    // replacement may not be started over a holder that could still own
    // sessions (issue #16, codex round 10, finding 2).
    let mut scene = Scene::new();
    let old = scene.mock_process(&[]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    let unrecorded = scene.mock_process(&[("MOCK_HOLDER_SILENT", "1")]);
    scene.restart("unrecorded-successor", &[]);
    scene.expect(1, &["runtime was not rebuilt", "without a record"]);
    assert!(
        scene.with_home(|| crate::runtime::is_process_running(unrecorded)),
        "the unrecorded holder was left running:\n{}",
        scene.output
    );
    drop(scene);

    // Another omtc's holder comes up while the restart is busy ending
    // the old one: the replacement this restart starts yields to it,
    // and the rebuild is complete on THAT holder — verified.
    let mut scene = Scene::new();
    let old = scene.mock_process(&[]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    scene.restart(
        "taken-over",
        &[
            knob("MOCK_SUCCESSOR", old.to_string()),
            knob("MOCK_HOLDER_YIELD", "1".into()),
        ],
    );
    scene.expect(0, &["was not started by this restart", "another omtc got there first"]);
    let now = scene.holder_now().expect("the successor holds the role");
    assert_ne!(now, old);
    scene.with_home(|| {
        assert_eq!(
            crate::runtime::endpoint_holder_is(now),
            Ok(()),
            "it is verifiably the holder behind the endpoint:\n{}",
            scene.output
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn the_rebuild_fails_cleanly_when_replacement_never_appears() {
    use crate::runtime::EndpointHolder;
    let knob = |key: &'static str, value: String| (key, value);

    // The replacement does not come up: incomplete, and nothing runs.
    let mut scene = Scene::new();
    let old = scene.mock_process(&[]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    scene.restart("incomplete", &[knob("MOCK_HOLDER_FAIL", "1".into())]);
    scene.expect(1, &["runtime was not rebuilt", "did not appear within"]);
    assert_eq!(scene.holder_now(), None, "no holder runs:\n{}", scene.output);
    assert_eq!(
        scene.with_home(crate::runtime::endpoint_holder),
        EndpointHolder::Silent
    );
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn the_rebuild_replaces_a_holder_that_exited_mid_query() {
    let knob = |key: &'static str, value: String| (key, value);

    // The old holder ends on its own while the installed binary is
    // being asked: it was running when the upgrade looked, so a holder
    // is what must run afterwards — and one is started.
    let mut scene = Scene::new();
    let old = scene.mock_process(&[("MOCK_EXIT_AFTER_MS", "2000")]);
    scene.await_holder(old);
    scene.install_records(old, "1.9.11");
    scene.restart("holder-self-exited", &[knob("MOCK_DELAY_MS", "3000".into())]);
    scene.expect(0, &["started the new pty-holder from the installed omtc"]);
    let now = scene.holder_now().expect("a holder runs after the restart");
    assert_ne!(now, old, "a replacement, not the old one:\n{}", scene.output);
    scene.with_home(|| assert_eq!(crate::runtime::endpoint_holder_is(now), Ok(())));
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn the_rebuild_replaces_a_transport_that_exited_mid_query() {
    let knob = |key: &'static str, value: String| (key, value);

    // The same for the other role: a holder AND a transport ran, and
    // the TRANSPORT ended on its own while the installed binary was
    // being asked. A transport was running when the upgrade looked, so
    // one is what must run afterwards — the holder is ended, and one
    // transport is started here, and waited for. (This rebuilt only the
    // holder: exit 0 with the transport gone.)
    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    scene.install_records(old_holder, "1.9.11");
    assert_eq!(scene.holder_now(), Some(old_holder));
    // Spawn the timed self-exiting transport AFTER all TEST_ENV_LOCK
    // checks so lock contention cannot eat into its 2s lifetime before
    // `scene.restart` snapshots it.
    let old_transport = scene.mock_transport(&[("MOCK_EXIT_AFTER_MS", "2000")]);
    scene.await_transport(old_transport);
    assert!(
        crate::runtime::is_process_running(old_transport),
        "the old transport must still be alive as the restart starts"
    );
    scene.restart(
        "transport-self-exited",
        &[
            knob("MOCK_DELAY_MS", "3000".into()),
            knob("MOCK_STAMP", omt_common::version::CLIENT.into()),
        ],
    );
    scene.expect(0, &["transport restarted (pid"]);
    let now = scene
        .with_home(|| crate::runtime::daemon_snapshot().map(|snapshot| snapshot.pid))
        .expect("a transport runs after the restart");
    assert_ne!(now, old_transport, "a replacement, not the old one:\n{}", scene.output);
    scene.with_home(|| {
        assert!(
            crate::runtime::daemon_holder_runtime_ready(),
            "and it is ready, with a holder:\n{}",
            scene.output
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn a_successor_registered_before_the_settle_is_verified_not_refused() {
    let mut scene = Scene::new();
    let record = scene.home.path().join(".omt").join("pty-holder.pid");
    let successor = scene.mock_process(&[]);
    scene.await_holder(successor);
    let handover = format!("{}:{}", record.display(), successor);
    let old = scene.mock_process(&[
        ("MOCK_HOLDER_SILENT", "1"),
        ("MOCK_WRITE_ON_TERM", handover.as_str()),
    ]);
    scene.install_records(old, "1.9.11");
    assert_eq!(scene.holder_now(), Some(old), "the snapshot is the old holder");
    scene.restart("successor-before-settle", &[]);
    scene.expect(
        0,
        &[
            "registered while the upgrade ran",
            "was not started by this restart",
            "another omtc got there first",
        ],
    );
    assert_eq!(scene.holder_now(), Some(successor), "its record was kept:\n{}", scene.output);
    scene.with_home(|| {
        assert_eq!(
            crate::runtime::endpoint_holder_is(successor),
            Ok(()),
            "it is verifiably the holder behind the endpoint:\n{}",
            scene.output
        );
    });
    assert_eq!(
        scene.holders_here(),
        vec![successor],
        "no replacement was started next to it:\n{}",
        scene.output
    );
    assert!(
        !scene.with_home(|| crate::runtime::is_process_running(old)),
        "the old holder was ended:\n{}",
        scene.output
    );
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn a_successor_that_does_not_answer_still_fails_the_rebuild() {
    let mut scene = Scene::new();
    let record = scene.home.path().join(".omt").join("pty-holder.pid");
    let successor = scene.mock_process(&[("MOCK_HOLDER_SILENT", "1")]);
    let handover = format!("{}:{}", record.display(), successor);
    let old = scene.mock_process(&[
        ("MOCK_HOLDER_SILENT", "1"),
        ("MOCK_WRITE_ON_TERM", handover.as_str()),
    ]);
    scene.install_records(old, "1.9.11");
    scene.restart("successor-silent", &[]);
    scene.expect(
        1,
        &[
            "runtime was not rebuilt",
            "the pty-holder's endpoint does not answer",
        ],
    );
    assert_eq!(
        scene.holder_now(),
        Some(successor),
        "the successor's record was kept, not removed:\n{}",
        scene.output
    );
    assert!(
        scene.with_home(|| crate::runtime::is_process_running(successor)),
        "the successor was not touched:\n{}",
        scene.output
    );
    assert_eq!(
        scene.holders_here(),
        vec![successor],
        "nothing was started next to it:\n{}",
        scene.output
    );
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn a_default_upgrade_hands_its_transport_a_takeover_that_ends_nothing() {
    use crate::cmd_takeover::KEEP_HOLDER_FLAG;
    use crate::runtime::stale_holder_tests::{start_effects, StartEffects};
    use crate::runtime::HolderPolicy;
    let knob = |key: &'static str, value: String| (key, value);
    let live = "read -r __";
    let nothing = StartEffects::default();

    // A transport runs, the holder's pid record is MISSING, and a
    // holder-shaped process of this instance lives without it.
    let mut scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let transport = scene.stand_in(&home, "start", live);
    let unrecorded = scene.stand_in(&home, "pty-holder", live);
    std::fs::write(home.join(".omt").join("terminal.pid"), format!("{transport}\n"))
        .unwrap();
    assert!(!home.join(".omt").join("pty-holder.pid").exists());
    let argv_file = home.join("takeover-argv");
    scene.restart_with(
        "default-upgrade-record-missing",
        &[knob("MOCK_TAKEOVER_ARGV", argv_file.to_string_lossy().into_owned())],
        false,
    );
    scene.expect(0, &[]);
    let argv: Vec<String> = std::fs::read_to_string(&argv_file)
        .expect("the takeover stand-in writes down its arguments")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        argv,
        ["takeover", KEEP_HOLDER_FLAG].map(String::from),
        "the upgrade's takeover keeps the holder although no record names one"
    );
    let keep = crate::cmd_takeover::keep_holder_requested(&argv);
    scene.with_home(|| {
        let (effects, refused) = start_effects(HolderPolicy::for_start(false, keep));
        assert_eq!(effects, nothing, "no sweep, no termination, no start under the default upgrade");
        for part in ["holder-shaped process(es)", "without a record", "nothing was started"] {
            assert!(
                refused.as_ref().err().is_some_and(|err| err.contains(part)),
                "{part:?} is missing from the start's answer: {refused:?}"
            );
        }
    });
    assert!(
        scene.with_home(|| crate::runtime::is_process_running(unrecorded)),
        "the unrecorded holder-shaped process is alive:\n{}",
        scene.output
    );
    drop(scene);

    // A transport and a holder run — the holder is recorded, verifiably
    // this installation's, and has lost its listener: the very holder
    // the ordinary ensure recycles.
    let mut scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let transport = scene.stand_in(&home, "start", live);
    std::fs::write(home.join(".omt").join("terminal.pid"), format!("{transport}\n"))
        .unwrap();
    let silent = scene.mock_process(&[("MOCK_HOLDER_NO_LISTEN", "1")]);
    let argv_file = home.join("takeover-argv");
    scene.restart_with(
        "default-upgrade-listener-gone",
        &[knob("MOCK_TAKEOVER_ARGV", argv_file.to_string_lossy().into_owned())],
        false,
    );
    scene.expect(0, &[]);
    let argv: Vec<String> = std::fs::read_to_string(&argv_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(argv, ["takeover", KEEP_HOLDER_FLAG].map(String::from));
    let keep = crate::cmd_takeover::keep_holder_requested(&argv);
    scene.with_home(|| {
        let (effects, refused) = start_effects(HolderPolicy::for_start(false, keep));
        assert_eq!(effects, nothing, "the holder that lost its listener is neither swept nor ended");
        let refused = refused.expect_err("it is left alone and reported");
        for part in [&format!("pid {silent}"), "left running", "nothing was started"] {
            assert!(refused.contains(part), "{part:?} is missing from: {refused}");
        }
        assert_eq!(
            crate::runtime::holder_record_pid(),
            Some(silent),
            "its record is kept"
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn only_the_worker_the_first_look_saw_is_ended() {
    let knob = |key: &'static str, value: String| (key, value);

    // The worker of the look is ended; the transport starts as usual.
    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let old_transport = scene.mock_transport(&[]);
    scene.await_transport(old_transport);
    let worker = scene.mock_transport(&[("MOCK_WORKER_ONLY", "1")]);
    let worker_record = scene.home.path().join(".omt").join("worker.pid");
    std::fs::write(&worker_record, format!("{worker}\n")).unwrap();
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "worker-of-the-look",
        &[knob("MOCK_STAMP", omt_common::version::CLIENT.into())],
    );
    scene.expect(0, &["transport restarted (pid"]);
    scene.with_home(|| {
        assert!(
            !crate::runtime::is_process_running(worker),
            "the worker the first look saw was ended:\n{}",
            scene.output
        );
        assert_eq!(crate::runtime::worker_record_pid(), None, "and its record went with it");
    });
    drop(scene);

    // A worker that registers while the installed binary is being asked
    // is some other start's: the restart reports it, ends neither, and
    // starts no transport next to it.
    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let old_transport = scene.mock_transport(&[]);
    scene.await_transport(old_transport);
    let first_look = scene.mock_transport(&[("MOCK_WORKER_ONLY", "1")]);
    let newcomer = scene.mock_transport(&[("MOCK_WORKER_ONLY", "1")]);
    let worker_record = scene.home.path().join(".omt").join("worker.pid");
    std::fs::write(&worker_record, format!("{first_look}\n")).unwrap();
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "worker-swapped",
        &[
            knob("MOCK_REWRITE", format!("{}:{}", worker_record.display(), newcomer)),
            knob("MOCK_STAMP", omt_common::version::CLIENT.into()),
        ],
    );
    scene.expect(
        1,
        &[
            "runtime was not rebuilt",
            "launcher's worker",
            "changed hands",
            "nothing was ended",
        ],
    );
    scene.with_home(|| {
        for (who, pid) in [
            ("the worker of the first look", first_look),
            ("the newcomer", newcomer),
            ("the old transport", old_transport),
            ("the old holder", old_holder),
        ] {
            assert!(
                crate::runtime::is_process_running(pid),
                "{who} (pid {pid}) was left alone:\n{}",
                scene.output
            );
        }
        assert_eq!(
            crate::runtime::worker_record_pid(),
            Some(newcomer),
            "the newcomer's record is the newcomer's"
        );
        assert_eq!(
            crate::runtime::daemon_snapshot().map(|snapshot| snapshot.pid),
            Some(old_transport),
            "the transport of the restart still runs: the worker pin came before any end:\n{}",
            scene.output
        );
    });
    drop(scene);

    // No worker at the first look: one that registers while the
    // installed binary is asked is found BEFORE the first end, and the
    // old runtime is left as it is (issue #16, codex round 11, finding
    // 1). Ending the holder and the transport the look did see used to
    // take the user's sessions away for a start that was already under
    // way.
    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let old_transport = scene.mock_transport(&[]);
    scene.await_transport(old_transport);
    let late_worker = scene.mock_transport(&[("MOCK_WORKER_ONLY", "1")]);
    let worker_record = scene.home.path().join(".omt").join("worker.pid");
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "worker-appeared",
        &[
            knob("MOCK_REWRITE", format!("{}:{}", worker_record.display(), late_worker)),
            knob("MOCK_STAMP", omt_common::version::CLIENT.into()),
        ],
    );
    scene.expect(
        1,
        &[
            "runtime was not rebuilt",
            "registered while the installed omtc was being asked",
            "another start got there first",
            "nothing was ended",
        ],
    );
    scene.with_home(|| {
        assert!(
            crate::runtime::is_process_running(old_holder),
            "the old holder was left alone:\n{}",
            scene.output
        );
        assert!(
            crate::runtime::is_process_running(old_transport),
            "the old transport was left alone:\n{}",
            scene.output
        );
        assert!(
            crate::runtime::is_process_running(late_worker),
            "the worker that appeared while the upgrade looked was left alone"
        );
        assert_eq!(crate::runtime::worker_record_pid(), Some(late_worker));
        assert_eq!(
            crate::runtime::daemon_snapshot().map(|snapshot| snapshot.pid),
            Some(old_transport),
            "nothing was started over the old transport:\n{}",
            scene.output
        );
    });
    drop(scene);

    // The worker that WAS the transport is the same process by
    // instance: the transport's end already ended it, and its record
    // is cleaned once — not a second pin for a recycled number.
    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let old_transport = scene.mock_transport(&[]);
    scene.await_transport(old_transport);
    let worker_record = scene.home.path().join(".omt").join("worker.pid");
    std::fs::write(&worker_record, format!("{old_transport}\n")).unwrap();
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "worker-is-the-transport",
        &[knob("MOCK_STAMP", omt_common::version::CLIENT.into())],
    );
    scene.expect(0, &["transport restarted (pid"]);
    scene.with_home(|| {
        assert!(!crate::runtime::is_process_running(old_transport), "the old transport is gone");
        assert_eq!(crate::runtime::worker_record_pid(), None, "its worker record went too");
        assert_ne!(
            crate::runtime::daemon_snapshot().map(|snapshot| snapshot.pid),
            Some(old_transport),
            "a new transport runs:\n{}",
            scene.output
        );
    });
    drop(scene);
}

/// issue #16, codex round 12 (P1, finding 1): a worker record that is
/// gone no longer authorizes ending the process the pin holds. The old
/// code read `NamesIt | Gone` as a pass and sent the signal; the pin
/// proves WHICH process was verified, not that the current record still
/// lets the restart end it. The pinned process is asked whether it has
/// exited; a live one stops the restart (Incomplete), and no transport
/// is started next to it.
#[cfg(target_os = "linux")]
#[test]
fn a_vanished_worker_record_does_not_authorize_ending_a_live_worker() {
    let knob = |key: &'static str, value: String| (key, value);

    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let worker_record = scene.home.path().join(".omt").join("worker.pid");
    let record_path = worker_record.display().to_string();
    // The old transport removes the worker's record as it is ended:
    // the record is gone by the time the restart turns to the worker,
    // whose pinned process is still running.
    let old_transport =
        scene.mock_transport(&[("MOCK_DELETE_ON_TERM", record_path.as_str())]);
    scene.await_transport(old_transport);
    let worker = scene.mock_transport(&[("MOCK_WORKER_ONLY", "1")]);
    std::fs::write(&worker_record, format!("{worker}\n")).unwrap();
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "worker-record-gone",
        &[knob("MOCK_STAMP", omt_common::version::CLIENT.into())],
    );
    scene.expect(
        1,
        &[
            "runtime was not rebuilt",
            "record is gone",
            "is still running",
            "the launcher's worker was NOT ended",
        ],
    );
    // The words follow the FACTS (issue #16, r14 review, finding 6):
    // "nothing was ended" was written in a branch that judged only the
    // independent worker, while the outer message appended the roles
    // this restart had already ended. Both halves must agree.
    for part in [
        "Already ended by this restart: transport",
        "pty-holder",
    ] {
        assert!(
            scene.output.contains(part),
            "{part:?} is missing from a report that ended those roles:\n{}",
            scene.output
        );
    }
    assert!(
        !scene.output.contains("nothing was ended"),
        "the report must not say nothing was ended while it names ended roles:\n{}",
        scene.output
    );
    scene.with_home(|| {
        assert!(
            crate::runtime::is_process_running(worker),
            "the pinned worker was left alone:\n{}",
            scene.output
        );
        assert!(
            !crate::runtime::is_process_running(old_transport),
            "the transport was ended before the worker's record was judged"
        );
        assert!(
            !crate::runtime::is_process_running(old_holder),
            "the pty-holder was ended by this restart, as the report says"
        );
        assert_eq!(
            crate::runtime::daemon_snapshot().map(|snapshot| snapshot.pid),
            None,
            "no transport was started over the live worker:\n{}",
            scene.output
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn a_transport_record_that_cannot_be_read_stops_the_start() {
    let knob = |key: &'static str, value: String| (key, value);

    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let transport_record = scene.home.path().join(".omt").join("terminal.pid");
    let old_transport = scene.mock_transport(&[(
        "MOCK_DIR_ON_TERM",
        transport_record.to_str().unwrap(),
    )]);
    scene.await_transport(old_transport);
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "transport-record-unreadable",
        &[knob("MOCK_STAMP", omt_common::version::CLIENT.into())],
    );
    scene.expect(
        1,
        &[
            "runtime was not rebuilt",
            "cannot be read",
            "no transport was started next to it",
        ],
    );
    scene.with_home(|| {
        assert!(
            transport_record.is_dir(),
            "the record the old transport left cannot be read:\n{}",
            scene.output
        );
        assert!(
            crate::runtime::daemon_snapshot().is_none(),
            "no replacement transport was started over it:\n{}",
            scene.output
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_record_that_cannot_be_read_stops_the_restart() {
    let knob = |key: &'static str, value: String| (key, value);

    let mut scene = Scene::new();
    let holder_record = scene.home.path().join(".omt").join("pty-holder.pid");
    let old_holder = scene
        .mock_process(&[("MOCK_DIR_ON_TERM", holder_record.to_str().unwrap())]);
    scene.await_holder(old_holder);
    let old_transport = scene.mock_transport(&[]);
    scene.await_transport(old_transport);
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "holder-record-unreadable",
        &[knob("MOCK_STAMP", omt_common::version::CLIENT.into())],
    );
    scene.expect(
        1,
        &[
            "runtime was not rebuilt",
            "cannot be read",
            "no holder was started next to it",
        ],
    );
    scene.with_home(|| {
        assert!(
            holder_record.is_dir(),
            "the record the old holder left cannot be read:\n{}",
            scene.output
        );
        assert!(
            crate::runtime::holder_look()
                != crate::runtime::SnapshotLook::Absent,
            "nothing claims the holder is simply absent:\n{}",
            scene.output
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn upgrade_restart_waits_for_installed_binary_version_not_upgrader_version() {
    let knob = |key: &'static str, value: String| (key, value);
    let new_version = "99.0.0";
    assert_ne!(new_version, omt_common::version::CLIENT);

    let mut scene = Scene::new();
    let old_holder = scene.mock_process(&[]);
    scene.await_holder(old_holder);
    let old_transport = scene.mock_transport(&[]);
    scene.await_transport(old_transport);
    scene.install_records(old_holder, "1.9.11");
    scene.restart(
        "upgrade-to-newer-version",
        &[
            knob("MOCK_VERSION", new_version.into()),
            knob("MOCK_STAMP", new_version.into()),
        ],
    );
    scene.expect(0, &["transport restarted (pid"]);
    scene.with_home(|| {
        assert!(
            crate::runtime::daemon_runtime_version_matches(new_version),
            "the restarted daemon must stamp the new binary's version:\n{}",
            scene.output
        );
        assert!(
            !crate::runtime::daemon_runtime_version_matches_current(),
            "the stamp must differ from the old upgrader's compiled-in CLIENT"
        );
    });
    drop(scene);
}

#[cfg(target_os = "linux")]
#[test]
fn a_fresh_installation_starts_a_holder_which_then_holds_the_seat() {
    use crate::holder_seat::{SeatError, SeatLock};
    use crate::runtime::{EndpointHolder, HolderStart};
    let scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let mock = scene.mock.clone();
    scene.with_home(|| {
        assert!(!SeatLock::path().exists(), "no lock");

        assert_eq!(crate::runtime::endpoint_holder(), EndpointHolder::Silent, "no endpoint");
        assert_eq!(crate::runtime::holder_record_pid(), None, "no record");
        assert_eq!(crate::runtime::holder_candidates(), crate::runtime::UnrecordedHolders::None, "no candidate");
        let start = crate::runtime::start_holder_from(&mock).expect("a holder comes up");
        let HolderStart::Started { pid, answering } = start else {
            panic!("nothing was there to answer: {start:?}")
        };
        assert_eq!(answering, EndpointHolder::Named(pid), "it recorded itself before it answered");
        assert_eq!(
            SeatLock::try_take().unwrap_err(),
            SeatError::Held,
            "the holder of this build that runs holds the seat"
        );
        assert_eq!(crate::runtime::endpoint_holder_is(pid), Ok(()));
    });
    let holders = scene.holders_here();
    assert_eq!(holders.len(), 1, "one holder, the one that was started");
    // Ended here (the scene cannot reach it as a child): the seat is
    // free again the moment the holder is gone.
    kill_stand_in_holders(&mock, &home);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !scene.holders_here().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(scene.holders_here().is_empty(), "the holder ended");
    scene.with_home(|| {
        let seat = SeatLock::try_take();
        assert!(seat.is_ok(), "released with the holder: {seat:?}");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_restart_starts_nothing_next_to_a_holder_that_answers_without_a_record() {
    let knob = |key: &'static str, value: String| (key, value);
    let mut scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let old = scene.stand_in(
        &home,
        "pty-holder",
        r#"while [[ ! -e "$HOME/.omt/handoff" ]]; do sleep 0.01; done
rm -f "$HOME/.omt/pty-holder.pid""#,
    );
    scene.install_records(old, "1.9.11");
    scene.restart(
        "answering-unrecorded",
        &[
            knob("MOCK_HOLDER_NO_SEAT", "1".into()),
            knob("MOCK_HOLDER_NO_RECORD", "1".into()),
        ],
    );
    scene.expect(1, &["runtime was not rebuilt", "names no pid"]);
    let holders = scene.holders_here();
    assert_eq!(
        holders.len(),
        1,
        "the holder that answered is the only one — nothing was started next to it; \
         holders now: {holders:?}\n{}",
        scene.output
    );
    assert!(
        !holders.contains(&old),
        "the old holder ended on its own; the one that runs is the other omtc's"
    );
    assert!(
        scene.with_home(|| crate::runtime::holder_record_pid().is_none()),
        "the record stayed lost — nobody wrote one over the holder that answers"
    );
    drop(scene);
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

#[test]
fn an_upgrade_that_changes_nothing_says_that_restart_holder_did_nothing() {
    let production = UPGRADE_SOURCE;
    assert_eq!(
        production.matches("say_restart_holder_did_nothing(restart_holder)").count(),
        5,
        "up to date, ahead of the channel, declined, bytes already match (metainfo), bytes \
         already match (manifest)"
    );
    let note = super::RESTART_HOLDER_DID_NOTHING;
    for part in ["--restart-holder did nothing", "`omtc restart`", "interrupts the sessions"] {
        assert!(note.contains(part), "{part:?} is missing from: {note}");
    }
    // Each early return of the metainfo path has it right before returning.
    let metainfo = production.split("async fn cmd_upgrade_via_metainfo(").nth(1).and_then(|rest| rest.split("\n}\n").next()).unwrap();
    assert_eq!(metainfo.matches("say_restart_holder_did_nothing(restart_holder);").count(), 4, "{metainfo}");
    let manifest = production.split("async fn cmd_upgrade_from_manifest(").nth(1).and_then(|rest| rest.split("\n}\n").next()).unwrap();
    assert!(manifest.contains("say_restart_holder_did_nothing(restart_holder);\n        return;"), "{manifest}");
}

#[test]
fn with_only_a_transport_running_the_takeover_keeps_the_holder_too() {
    use super::{post_swap_step, takeover_arguments, HolderUpgradePlan};
    assert_eq!(decide_holder_upgrade(None, false), Nothing);
    assert_eq!(decide_holder_upgrade(None, true), Nothing, "no holder: nothing to restart");
    let plan = HolderUpgradePlan {
        decision: Nothing,
        target_holder: omt_common::version::HOLDER.to_string(),
        notice: None,
    };
    assert_eq!(
        takeover_arguments(post_swap_step(&plan, false).0),
        Some(&["takeover", crate::cmd_takeover::KEEP_HOLDER_FLAG][..]),
        "the only takeover the upgrade starts is the one that keeps the holder"
    );
    let plan = super::holder_upgrade_plan(true, None, false);
    assert_ne!(plan.decision, Nothing, "a holder that recorded nothing is not 'no holder'");
}
