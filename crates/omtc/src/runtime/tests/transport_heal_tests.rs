use super::*;

#[test]
fn heal_decision_matrix() {
    use TransportHeal::*;
    // Pid file names a live transport — nothing to heal, scan skipped.
    assert_eq!(transport_heal_decision(Some(11), &[22]), Tracked(11));
    // File lost/stale and no survivor: genuinely not running.
    assert_eq!(transport_heal_decision(None, &[]), NoneRunning);
    // The issue-#12 case: exactly one survivor → re-register the file.
    assert_eq!(transport_heal_decision(None, &[42]), Reregister(42));
    // Takeover-race debris: several survivors → sweep, then one clean
    // start. A stale pid file's dead pid is not a "tracked" input.
    assert_eq!(
        transport_heal_decision(None, &[42, 43]),
        Sweep(vec![42, 43])
    );
}

/// A young process whose argv (`<bin> start`) passes the transport
/// matcher — stands in for a survivor. stdout is a pipe nobody drains
/// so `yes` blocks instead of spinning.
#[cfg(unix)]
pub(super) fn transport_shaped_child() -> std::process::Child {
    let child = std::process::Command::new("yes")
        .arg("start")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn transport-shaped child");
    // Wait out the fork→exec window: until exec completes,
    // /proc/<pid>/cmdline still shows the PARENT's argv, and these
    // tests assert on argv/grace with ZERO grace (production's 30s
    // registration grace dwarfs this window).
    for _ in 0..25 {
        if is_transport_candidate(child.id()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    child
}

#[test]
fn a_record_that_appeared_is_an_owner_only_if_it_is_a_live_transport() {
    use TransportRecordStanding::{Running, Stale, Unknown as StandingUnknown};
    assert_eq!(
        appeared_record_outcome(PidRecordRead::Pid(7), |_| Running),
        ReregisterOutcome::OwnerAppeared(7)
    );
    let not_live = appeared_record_outcome(PidRecordRead::Pid(7), |_| Stale);
    assert!(
        matches!(&not_live, ReregisterOutcome::WriteFailed(why) if why.contains("not a live transport")),
        "{not_live:?}"
    );
    let unknown = appeared_record_outcome(PidRecordRead::Pid(7), |_| {
        StandingUnknown("no cmdline".into())
    });
    assert!(
        matches!(&unknown, ReregisterOutcome::WriteFailed(why) if why.contains("cannot be told")),
        "{unknown:?}"
    );
    for record in [
        PidRecordRead::Unparseable,
        PidRecordRead::Unreadable("it cannot be read".into()),
        PidRecordRead::Missing,
    ] {
        assert!(
            matches!(
                appeared_record_outcome(record, |_| panic!("no pid to judge")),
                ReregisterOutcome::WriteFailed(_)
            ),
            "a record that is not a live pid is no owner"
        );
    }
}

#[cfg(unix)]
#[test]
fn reregister_leaves_a_record_it_cannot_read() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let pid_file = temp.path().join(".omt").join("terminal.pid");
    // A directory where the record should be: reading it as a file
    // fails with an I/O error that is not "not found".
    std::fs::create_dir(&pid_file).unwrap();
    let mut child = transport_shaped_child();
    temp_env::with_var("HOME", Some(temp.path()), || {
        let outcome =
            reregister_lost_pid_file_with_grace(child.id(), std::time::Duration::ZERO);
        assert!(
            matches!(&outcome, ReregisterOutcome::WriteFailed(why) if why.contains("cannot be read")),
            "{outcome:?}"
        );
        assert!(pid_file.is_dir(), "the unreadable record was left exactly where it was");
    });
    child.kill().ok();
    child.wait().ok();
}

#[cfg(unix)]
#[test]
fn reregister_writes_the_survivor_under_a_lost_pid_file() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let mut child = transport_shaped_child();
    temp_env::with_var("HOME", Some(temp.path()), || {
        // No pid file at all (the lost-file state). Grace 0: the test's
        // stand-in child is young.
        assert_eq!(
            reregister_lost_pid_file_with_grace(child.id(), std::time::Duration::ZERO),
            ReregisterOutcome::Registered
        );
        let pid_file = temp.path().join(".omt/terminal.pid");
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap().trim(),
            child.id().to_string()
        );
        // A stale file is replaced the same way (dead pid on record).
        std::fs::write(&pid_file, "999999999\n").unwrap();
        assert_eq!(
            reregister_lost_pid_file_with_grace(child.id(), std::time::Duration::ZERO),
            ReregisterOutcome::Registered
        );
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap().trim(),
            child.id().to_string()
        );
    });
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
#[test]
fn reregister_yields_to_a_live_owner_on_the_file() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let mut owner = transport_shaped_child();
    let mut loser = transport_shaped_child();
    temp_env::with_var("HOME", Some(temp.path()), || {
        let pid_file = temp.path().join(".omt/terminal.pid");
        std::fs::write(&pid_file, format!("{}\n", owner.id())).unwrap();
        assert_eq!(
            reregister_lost_pid_file_with_grace(loser.id(), std::time::Duration::ZERO),
            ReregisterOutcome::OwnerAppeared(owner.id())
        );
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap().trim(),
            owner.id().to_string(),
            "the live owner's registration must stay untouched"
        );
    });
    let _ = owner.kill();
    let _ = owner.wait();
    let _ = loser.kill();
    let _ = loser.wait();
}

#[cfg(target_os = "linux")]
#[test]
fn reregister_keeps_a_current_record_it_cannot_judge() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let mut survivor = transport_shaped_child();
    let mut current = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a live non-transport on the record");
    temp_env::with_var("HOME", Some(temp.path()), || {
        let pid_file = temp.path().join(".omt/terminal.pid");
        std::fs::write(&pid_file, format!("{}\n", current.id())).unwrap();
        let outcome = reregister_lost_pid_file_with(
            survivor.id(),
            std::time::Duration::ZERO,
            |_| RoleReading::Unknown("the command line cannot be read".to_string()),
        );
        match outcome {
            ReregisterOutcome::WriteFailed(why) => {
                assert!(why.contains("cannot be told"), "{why}");
            }
            other => panic!("an unjudgeable record is not replaced: {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap().trim(),
            current.id().to_string(),
            "the record is left as it was"
        );
    });
    let _ = survivor.kill();
    let _ = survivor.wait();
    let _ = current.kill();
    let _ = current.wait();
}

#[cfg(target_os = "linux")]
#[test]
fn reregister_refuses_candidates_younger_than_the_grace() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let mut child = transport_shaped_child();
    temp_env::with_var("HOME", Some(temp.path()), || {
        let pid_file = temp.path().join(".omt/terminal.pid");
        assert_eq!(
            reregister_lost_pid_file_with_grace(child.id(), TRANSPORT_REGISTRATION_GRACE),
            ReregisterOutcome::CandidateGone,
            "a young transport-shaped process is a starting `omtc start`, not a survivor"
        );
        assert!(!pid_file.exists(), "refusal must not create the pid file");
    });
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
#[test]
fn reregister_refuses_a_live_non_transport_pid() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_var("HOME", Some(temp.path()), || {
        let pid_file = temp.path().join(".omt/terminal.pid");
        // This test process is alive but its argv is not a transport —
        // the survivor check must refuse and leave the file untouched.
        std::fs::write(&pid_file, "999999999\n").unwrap();
        assert_eq!(
            reregister_lost_pid_file_with_grace(std::process::id(), std::time::Duration::ZERO),
            ReregisterOutcome::CandidateGone
        );
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap().trim(),
            "999999999",
            "refusal must leave the file untouched"
        );
    });
}

#[cfg(target_os = "linux")]
#[test]
fn scan_admits_resumed_text_but_requires_transport_argv() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    // `--` matters: uutils coreutils `yes` option-parses `--resumed`
    // and exits 1 where GNU treats it as a plain operand.
    let mut child = std::process::Command::new("yes")
        .args(["--", "omtc", "start", "--resumed"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn pattern-matching child");
    // Same instance scope as this test process (inherited HOME — that
    // is what instance_scope_of reads from /proc).
    std::thread::sleep(std::time::Duration::from_millis(300));
    let textual = scoped_orphan_candidates(
        daemon_orphan_process_pattern(),
        read_pid_file(&pid_file_path()),
        "transport",
    );
    assert!(
        textual.contains(&child.id()),
        "the ( |$) tail must admit an `omtc start --resumed` cmdline"
    );
    let scanned = find_untracked_transports_with_grace(std::time::Duration::ZERO);
    assert!(
        !scanned.contains(&child.id()),
        "a text-carrying non-transport must never become a heal candidate"
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
#[test]
fn a_sweep_that_keeps_a_live_candidate_stops_the_start() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    std::fs::write(
        temp.path().join("start"),
        "while :; do sleep 1; done\n",
    )
    .unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let spawn = |extra: &[&str]| {
                let mut command = std::process::Command::new("bash");
                command
                    .args(["-c", "exec -a omtc bash start \"$@\"", "omtc"])
                    .args(extra.iter().copied())
                    .current_dir(temp.path())
                    .env("HOME", temp.path())
                    .env_remove("OMT_DIR")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                command.spawn().expect("a transport-shaped stand-in")
            };
            // Drop reaps both even if an assertion below panics: these
            // are `while :` stand-ins (issue #16, r14 review, finding
            // 7 — the old plain `Child`s outlived a failing test).
            let mut exact = super::ChildGuard::new(spawn(&[]));
            let mut liberal = super::ChildGuard::new(spawn(&["--resumed", "--resumed"]));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let found =
                    find_untracked_transports_with_grace(std::time::Duration::ZERO);
                if found.contains(&exact.id()) && found.contains(&liberal.id()) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the two candidates were not scanned: {found:?} (exact {}, liberal {})",
                    exact.id(),
                    liberal.id()
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let outcome = kill_transport_pids(&[exact.id(), liberal.id()]);
            match &outcome {
                SweepOutcome::Unconfirmed(left) => {
                    assert!(
                        left.iter().any(|(pid, why)| *pid == liberal.id()
                            && why.contains("does not end by")),
                        "the live liberal candidate is reported: {left:?}"
                    );
                    assert!(
                        left.iter().all(|(pid, _)| *pid != exact.id()),
                        "the exact candidate is confirmed gone: {left:?}"
                    );
                }
                SweepOutcome::Cleared => panic!("a live candidate was left, the sweep says cleared"),
            }
            assert!(exact.try_wait().unwrap().is_some(), "the exact transport is gone");
            assert!(
                liberal.try_wait().unwrap().is_none(),
                "the candidate the sweep kept is still running"
            );
            // The caller's start, stood in for: it may only run when the
            // production answer says every old transport is gone.
            let spawned = std::cell::Cell::new(0);
            if outcome.is_cleared() {
                spawned.set(spawned.get() + 1);
            }
            assert_eq!(
                spawned.get(),
                0,
                "a sweep that kept a live candidate must not start a fresh transport"
            );
            let _ = liberal.kill();
            let _ = liberal.wait();
            let _ = exact.wait();
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_sweep_without_a_confirmed_exit_never_lets_a_start_begin() {
    use super::{ProcessLiveness, SweepOutcome};
    use std::cell::Cell;
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let pid = std::process::id();
    let exact = b"omtc\0start\0".to_vec();
    let assert_refused = |outcome: &SweepOutcome, needle: &str| {
        match outcome {
            SweepOutcome::Unconfirmed(left) => assert!(
                left.iter()
                    .any(|(left, why)| *left == pid && why.contains(needle)),
                "{needle:?} is not reported: {left:?}"
            ),
            SweepOutcome::Cleared => panic!("an unconfirmed candidate was reported cleared"),
        }
        // The outer start sees only the answer; it must not run.
        let started = Cell::new(0);
        if outcome.is_cleared() {
            started.set(started.get() + 1);
        }
        assert_eq!(started.get(), 0, "an unconfirmed sweep must not start a transport");
    };

    // The process outlives the SIGKILL wait: still alive each time.
    let signals = Cell::new(0);
    let outcome = super::kill_transport_pids_with(
        &[pid],
        |_| ProcessLiveness::Alive,
        |_| Ok(exact.clone()),
        |_| {
            signals.set(signals.get() + 1);
            Ok(())
        },
        std::time::Duration::ZERO,
    );
    assert_eq!(signals.get(), 1);
    assert_refused(&outcome, "did not stop within 5s");

    // The probe stops answering after the signal: not an exit.
    let calls = Cell::new(0);
    let outcome = super::kill_transport_pids_with(
        &[pid],
        |_| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                ProcessLiveness::Alive
            } else {
                ProcessLiveness::Unknown
            }
        },
        |_| Ok(exact.clone()),
        |_| Ok(()),
        std::time::Duration::ZERO,
    );
    assert_refused(&outcome, "could not be told");

    // Bytes but no complete record: the old code had two false
    // matchers and skipped it as another program's.
    let signals = Cell::new(0);
    let outcome = super::kill_transport_pids_with(
        &[pid],
        |_| ProcessLiveness::Alive,
        |_| Ok(b"omtc\0start".to_vec()),
        |_| {
            signals.set(signals.get() + 1);
            Ok(())
        },
        std::time::Duration::ZERO,
    );
    assert_eq!(signals.get(), 0, "an unjudgeable line is not signalled");
    assert_refused(&outcome, "not a complete record");

    // A confirmed exit clears the candidate: the probe says Dead right
    // after the signal.
    let calls = Cell::new(0);
    let outcome = super::kill_transport_pids_with(
        &[pid],
        |_| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                ProcessLiveness::Alive
            } else {
                ProcessLiveness::Dead
            }
        },
        |_| Ok(exact.clone()),
        |_| Ok(()),
        std::time::Duration::ZERO,
    );
    assert_eq!(outcome, SweepOutcome::Cleared);
}

#[cfg(target_os = "linux")]
#[test]
fn process_older_than_reads_proc_stat_age() {
    assert!(process_older_than(
        std::process::id(),
        std::time::Duration::ZERO
    ));
    assert!(!process_older_than(
        std::process::id(),
        std::time::Duration::from_secs(3600)
    ));
}
