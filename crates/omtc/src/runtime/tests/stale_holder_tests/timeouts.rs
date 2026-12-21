use super::*;

/// issue #16, codex round 3, through the production entry: a holder
/// that lost its listener but did NOT end — the signal could not be
/// sent, its exit could not be confirmed, or it outlived the wait — is
/// not replaced. Nothing starts next to it, its record stays, and the
/// caller is told. The old code logged a warning and started the new
/// holder all the same.
#[cfg(target_os = "linux")]
#[test]
fn a_holder_that_did_not_end_is_not_replaced() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    // This installation's pty-holder, with no endpoint left.
    let mut holder = fake_holder(temp.path());
    let pid = holder.pid();
    std::fs::write(&record, pid.to_string()).unwrap();
    age_record(&record);

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            // The stand-in is a shell: make the shell this installation's
            // binary, as the launcher slot.
            link_shell_at(
                &omt_common::paths::omtc_run_path(),
                temp.path(),
                &binary_of(pid),
            );
            assert_eq!(crate::runtime::holder_pid_identity(pid), Ours);
            assert_eq!(
                crate::runtime::probe_holder_with_retry(&crate::runtime::holder::holder_socket_path()),
                ListenerGone,
                "no endpoint under this HOME"
            );

            // What the ending reported, and the words the test names it by.
            type Refusal = (&'static str, fn() -> crate::runtime::HolderExit);
            let refusals: [Refusal; 3] = [
                ("the signal was not sent", || {
                    crate::runtime::HolderExit::SendFailed(std::io::Error::from_raw_os_error(1))
                }),
                ("the exit could not be confirmed", || {
                    crate::runtime::HolderExit::WaitFailed(std::io::Error::from_raw_os_error(4))
                }),
                ("it outlived the wait", || crate::runtime::HolderExit::StillAlive),
            ];
            for (what, outcome) in refusals {
                let spawns = spawns::zero();
                let outcome = outcome();
                let named = record.clone();
                let result = crate::runtime::ensure_holder_running_with(test_hooks(
                    spawns::counting(spawns.clone()),
                    Box::new(move |_pinned, pid| {
                        assert_eq!(std::fs::read_to_string(&named).unwrap(), pid.to_string());
                        crate::runtime::holder_is_replaced_only_once_gone(pid, outcome)
                    })
                ));
                let err = result.expect_err(what);
                assert_eq!(spawns.get(), 0, "{what}: a holder was started anyway");
                assert!(
                    err.contains(&format!("pid {pid}")) && err.contains("Nothing was started"),
                    "{what}: {err}"
                );
                assert_eq!(
                    std::fs::read_to_string(&record).unwrap(),
                    pid.to_string(),
                    "{what}: the record was not kept"
                );
                assert_eq!(
                    holder.child.try_wait().unwrap(),
                    None,
                    "{what}: the holder was touched"
                );
            }

            // Confirmed gone — the real ending, through the pin: the
            // replacement starts.
            let spawns = spawns::zero();
            let result = crate::runtime::ensure_holder_running_with(test_hooks(
                spawns::counting(spawns.clone()),
                Box::new(|pinned, pid| {
                    crate::runtime::holder_is_replaced_only_once_gone(
                        pid,
                        pinned.terminate(std::time::Duration::from_secs(5)),
                    )
                })
            ));
            assert_eq!(
                result.unwrap_err(),
                "cannot start pty-holder: started (not really)"
            );
            assert_eq!(
                spawns.get(),
                1,
                "the replacement is started once the old holder is gone"
            );
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(holder.reap().signal(), Some(libc::SIGKILL));
        },
    );
}

#[test]
fn only_a_confirmed_exit_lets_the_replacement_start() {
    use crate::runtime::HolderExit;
    assert_eq!(
        crate::runtime::holder_is_replaced_only_once_gone(4242, HolderExit::Exited),
        Ok(())
    );
    let refused = [
        (
            "the signal was not sent",
            HolderExit::SendFailed(std::io::Error::from_raw_os_error(1)),
            "could not signal holder (pid 4242)",
        ),
        (
            "the exit could not be confirmed",
            HolderExit::WaitFailed(std::io::Error::from_raw_os_error(4)),
            "could not confirm it ended",
        ),
        (
            "it outlived the wait",
            HolderExit::StillAlive,
            "did not end within the wait after SIGKILL",
        ),
    ];
    for (what, outcome, expected) in refused {
        let err = crate::runtime::holder_is_replaced_only_once_gone(4242, outcome).expect_err(what);
        assert!(err.contains(expected), "{what}: {err}");
        assert!(
            err.contains("Nothing was started"),
            "{what}: the message must say that nothing was started: {err}"
        );
        assert!(
            !err.contains("omtc restart"),
            "{what}: a later restart judges by the bare pid — not something to suggest here: {err}"
        );
        assert!(
            !err.contains("left running"),
            "{what}: a signal that could not be sent says nothing about the holder: {err}"
        );
    }
}

/// A signal that could not be sent is reported as that alone: not as a
/// wait that ran out (the holder was never asked to exit), and without
/// spending the wait on it.
#[cfg(target_os = "linux")]
#[test]
fn a_signal_that_was_not_sent_is_not_passed_off_as_a_timeout() {
    use std::os::fd::AsRawFd;
    use std::time::Duration;
    let (read_end, _write_end) = pipe();
    let started = std::time::Instant::now();
    let outcome = crate::runtime::terminate_via(read_end.as_raw_fd(), Duration::from_secs(5));
    match outcome {
        crate::runtime::HolderExit::SendFailed(error) => {
            // The kernel answers EBADF for an fd that is not a pidfd.
            assert_eq!(error.raw_os_error(), Some(libc::EBADF), "{error}");
        }
        other => panic!("a pipe fd takes no signal; got {other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "waited for an exit that was never asked for"
    );
}

/// The wait behind `PinnedHolder::terminate`,
/// on real fds. Nothing to read: the limit passes and the answer is
/// "not exited". Signals that interrupt `poll` (it fails with `EINTR`
/// when not told to resume) change neither: the wait keeps its whole
/// budget and still answers "not exited" — an error would refuse a
/// healthy recycle on any stray signal, an early return would report a
/// holder that is about to exit as still running.
#[cfg(target_os = "linux")]
#[test]
fn the_exit_wait_keeps_its_budget_through_interrupted_polls() {
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};
    let (read_end, write_end) = pipe();

    // Nothing to read: the limit passes.
    let started = Instant::now();
    let exited =
        crate::runtime::wait_pidfd_readable(read_end.as_raw_fd(), Duration::from_millis(100)).unwrap();
    assert!(!exited, "nothing to read: the limit passes without an exit");
    assert!(started.elapsed() >= Duration::from_millis(100));

    // Interrupted over and over: the whole budget, the same answer.
    let handler = NoRestartHandler::install();
    let mut interrupter = Interrupter::start(6, Duration::from_millis(20));
    let started = Instant::now();
    let outcome = crate::runtime::wait_pidfd_readable(read_end.as_raw_fd(), Duration::from_millis(150));
    let waited = started.elapsed();
    interrupter.finish();
    drop(handler);
    assert!(
        !outcome.expect("an interrupted wait is neither failed nor cut short"),
        "nothing was written: the answer stays \"not exited\""
    );
    assert!(waited >= Duration::from_millis(150), "the wait was cut short: {waited:?}");

    // Something to read: reported at once, far inside the limit.
    let written = unsafe { libc::write(write_end.as_raw_fd(), b"x".as_ptr().cast(), 1) };
    assert_eq!(written, 1);
    let started = Instant::now();
    let exited =
        crate::runtime::wait_pidfd_readable(read_end.as_raw_fd(), Duration::from_secs(5)).unwrap();
    assert!(exited, "something to read is the exit");
    assert!(started.elapsed() < Duration::from_secs(1));

    // A writing end that closed with nothing sent is readable too — what
    // a pidfd looks like once its process exited.
    let (closed_read_end, closed_write_end) = pipe();
    drop(closed_write_end);
    let exited = crate::runtime::wait_pidfd_readable(closed_read_end.as_raw_fd(), Duration::from_secs(5))
        .unwrap();
    assert!(exited, "a closed writing end reads as the exit");
}

#[test]
fn a_holder_still_inside_its_startup_grace_is_waited_for() {
    for identity in [Ours, Foreign, Unknown] {
        for probe in [ListenerGone, NoAnswer] {
            assert_eq!(
                decide_stale_holder(identity, probe, true),
                WaitForStartup,
                "{identity:?} + {probe:?} inside the grace"
            );
        }
    }
    // Past the grace the same evidence is judged normally.
    assert_eq!(decide_stale_holder(Ours, ListenerGone, false), KillAndRespawn);
}

/// The grace is read off the pid file's own age (only the holder writes
/// that file). An age that cannot be read gives no protection — and no
/// harm: the decision falls back to the endpoint evidence alone.
#[test]
fn startup_grace_follows_the_record_age() {
    use std::time::Duration;
    assert!(crate::runtime::holder_record_is_starting(Some(Duration::ZERO)));
    assert!(crate::runtime::holder_record_is_starting(Some(
        crate::runtime::HOLDER_START_GRACE - Duration::from_millis(1)
    )));
    assert!(!crate::runtime::holder_record_is_starting(Some(crate::runtime::HOLDER_START_GRACE)));
    assert!(!crate::runtime::holder_record_is_starting(Some(Duration::from_secs(3600))));
    assert!(!crate::runtime::holder_record_is_starting(None));
}

#[cfg(unix)]
#[test]
fn record_age_reads_the_pid_file_mtime() {
    let temp = tempfile::TempDir::new().unwrap();
    let record = temp.path().join("pty-holder.pid");
    std::fs::write(&record, "4242").unwrap();

    let fresh = crate::runtime::record_age(&record).expect("mtime of a fresh file");
    assert!(crate::runtime::holder_record_is_starting(Some(fresh)), "fresh: {fresh:?}");

    // Same file, written a minute ago (mtime is all the cache looks at).
    let times = std::fs::FileTimes::new().set_modified(
        std::time::SystemTime::now() - std::time::Duration::from_secs(60),
    );
    std::fs::File::open(&record).unwrap().set_times(times).unwrap();
    let old = crate::runtime::record_age(&record).expect("mtime after back-dating");
    assert!(!crate::runtime::holder_record_is_starting(Some(old)), "old: {old:?}");

    assert_eq!(crate::runtime::record_age(&temp.path().join("nope.pid")), None);
}
