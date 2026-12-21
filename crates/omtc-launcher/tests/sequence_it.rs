//! Integration tests for the slot-bootstrap sequence. Each test sets OMT_DIR
//! to a TempDir so it never touches the real ~/.omt. Since the gitea#29
//! merge the sequence is a library call inside `omtc start` (no standalone
//! launcher binary), so these drive `sequence::run_with_omt_dir`
//! in-process; every case is arranged to stop BEFORE the spawn step, which
//! would otherwise exec or exit the test process.
//!
//! The OMT_DIR env var is process-wide: the tests serialize on a shared
//! mutex AND restore the previous value (gitea#29 codex review P2 — without
//! the lock, parallel runs raced and flipped each other's fixture dirs).

use std::sync::Mutex;
#[cfg(unix)] // only the unix worker-alive test below waits on time
use std::time::Duration;
use tempfile::tempdir;

static OMT_DIR_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn missing_omtc_exits_2() {
    let _guard = OMT_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempdir().unwrap();
    let code = omtc_launcher::sequence::run_with_omt_dir(
        vec!["omtc".into(), "start".into()],
        d.path(),
    );
    assert_eq!(code, 2);
    let log = std::fs::read_to_string(d.path().join("autostart.log")).unwrap();
    assert!(log.contains("missing"), "log: {log}");
}

#[cfg(unix)]
#[test]
fn second_start_exits_quickly_when_worker_holds_lock() {
    use omtc_launcher::lock::LauncherLock;
    use std::os::unix::fs::symlink;
    use std::time::Instant;

    let _guard = OMT_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let d = tempdir().unwrap();
    let run_path = d.path().join("omtc-run");
    symlink(std::env::current_exe().unwrap(), &run_path).unwrap();
    std::fs::write(
        d.path().join("worker.pid"),
        format!("{}\n", std::process::id()),
    )
    .unwrap();
    let _held = LauncherLock::try_acquire_with_timeout(
        &d.path().join("launcher.lock"),
        Duration::from_millis(100),
    )
    .unwrap();

    let started = Instant::now();
    let code = omtc_launcher::sequence::run_with_omt_dir(
        vec!["omtc".into(), "start".into()],
        d.path(),
    );
    let elapsed = started.elapsed();

    // The original integration test required a second start to give up
    // within 2s (worker-alive gate) — keep that contract now that the
    // sequence runs in-process.
    assert!(
        elapsed <= Duration::from_secs(2),
        "second start should exit via the worker-alive gate quickly, took {elapsed:?}"
    );
    assert_eq!(code, 0);
    let log = std::fs::read_to_string(d.path().join("autostart.log")).unwrap();
    assert!(
        log.contains("worker already running"),
        "expected worker-alive gate log, got: {log}"
    );
}
