use super::*;

#[test]
fn a_pre_existing_non_worker_record_is_not_a_registration_that_appeared() {
    let world = Installation::new();
    world.with(|| {
        // A live process that is not the launcher's worker.
        let plain = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("a live non-worker");
        let plain = crate::runtime::ChildGuard::new(plain);
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", plain.id()),
        )
        .unwrap();

        let first = crate::runtime::slot_worker_observation();
        assert_eq!(first.recorded_pid, Some(plain.id()));
        assert!(
            first.recorded_instance.is_some(),
            "the observation keeps the instance behind an Absent verdict"
        );
        assert!(
            matches!(first.look(), crate::runtime::SnapshotLook::Absent),
            "a live non-worker is not the launcher's worker"
        );

        // The transport stage sees the same record and tolerates it:
        // nothing registered while the restart waited.
        crate::runtime::kill_confirmed_orphan_transports_with(&[], &first, |_| {
            crate::runtime::SignalAttempt::Sent
        })
            .expect("the untouched non-worker record is not a new registration");

        // A different pid is a successor and stops the stage.
        let worker = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", worker.pid()),
        )
        .unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_transports_with(&[], &first, |_| {
            crate::runtime::SignalAttempt::Sent
        })
            .expect_err("a different pid is a new registration");
        assert!(refused.contains("registered"), "{refused}");
        assert!(worker.alive(), "the successor was not signalled");

        // The same pid with another instance behind it is a successor
        // too: the record's text alone does not identify the process.
        let recycled = crate::runtime::SlotWorkerObservation {
            recorded_pid: Some(worker.pid()),
            recorded_instance: crate::runtime::ProcessSnapshot::of(worker.pid())
                .instance
                .map(|instance| instance.wrapping_add(1)),
            look: crate::runtime::SnapshotLook::Absent,
        };
        let refused = crate::runtime::kill_confirmed_orphan_transports_with(&[], &recycled, |_| {
            crate::runtime::SignalAttempt::Sent
        })
            .expect_err("another instance behind the number is not the first registration");
        assert!(
            refused.contains("does not name the process the first look observed"),
            "{refused}"
        );
        assert!(worker.alive(), "the successor was not signalled");

        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        drop(worker);
        drop(plain);
    });
}

#[test]
fn a_worker_record_confirmed_gone_is_not_carried_to_the_transport_stage() {
    use crate::runtime::{PidRecordRead, ProcessLiveness, RoleReading, SignalAttempt};
    let world = Installation::new();
    world.with(|| {
        let stand_in = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("a live process for the number");
        let stand_in = crate::runtime::ChildGuard::new(stand_in);
        let pid = stand_in.id();

        let reads = std::cell::Cell::new(0);
        let observation = crate::runtime::slot_worker_observation_readers(
            || {
                let n = reads.get();
                reads.set(n + 1);
                if n == 0 {
                    PidRecordRead::Pid(pid)
                } else {
                    PidRecordRead::Missing
                }
            },
            |_| ProcessLiveness::Alive,
            |_| RoleReading::NotRole,
            |_| omtc_lib::uds_client::process_instance(pid),
        );
        assert!(
            matches!(observation.look(), crate::runtime::SnapshotLook::Absent),
            "the role verdict is still absence"
        );
        assert_eq!(
            observation.recorded_pid, None,
            "a record confirmed gone is no registration to tolerate"
        );
        assert_eq!(observation.recorded_instance, None);

        // A registration that names the SAME number from now on is a new
        // one and stops the transport stage.
        std::fs::write(omt_common::paths::worker_pid_path(), format!("{pid}\n")).unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_transports_with(
            &[],
            &observation,
            |_| SignalAttempt::Sent,
        )
        .expect_err("the record disappeared before this registration appeared");
        assert!(refused.contains("registered"), "{refused}");
        assert_eq!(
            crate::runtime::process_liveness(pid),
            crate::runtime::ProcessLiveness::Alive,
            "nothing was signalled"
        );
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        drop(stand_in);
    });
}

#[test]
fn a_negative_verdict_keeps_the_instance_it_was_judged_of() {
    use crate::runtime::{PidRecordRead, ProcessLiveness, RoleReading};
    let reads = std::cell::Cell::new(0);
    let instances = std::cell::Cell::new(0);
    let observation = crate::runtime::slot_worker_observation_readers(
        || {
            let n = reads.get();
            reads.set(n + 1);
            PidRecordRead::Pid(4242)
        },
        |_| ProcessLiveness::Alive,
        |_| RoleReading::NotRole,
        |_| {
            // Bracketed read pair, then (in the old code) one extra read
            // after the verdict.
            let n = instances.get();
            instances.set(n + 1);
            [Some(7), Some(7), Some(99)].get(n).copied().flatten()
        },
    );
    assert!(matches!(observation.look(), crate::runtime::SnapshotLook::Absent));
    assert_eq!(observation.recorded_pid, Some(4242));
    assert_eq!(
        observation.recorded_instance,
        Some(7),
        "the instance is the one the role was judged of, not a later read's"
    );
}

#[test]
fn two_disagreeing_instance_reads_leave_the_negative_verdict_untied() {
    use crate::runtime::{PidRecordRead, ProcessLiveness, RoleReading};
    let reads = std::cell::Cell::new(0);
    let instances = std::cell::Cell::new(0);
    let observation = crate::runtime::slot_worker_observation_readers(
        || {
            let n = reads.get();
            reads.set(n + 1);
            PidRecordRead::Pid(4242)
        },
        |_| ProcessLiveness::Alive,
        |_| RoleReading::NotRole,
        |_| {
            let n = instances.get();
            instances.set(n + 1);
            [Some(7), Some(8), Some(99)].get(n).copied().flatten()
        },
    );
    assert!(
        matches!(observation.look(), crate::runtime::SnapshotLook::Unknown(_)),
        "an untied number is not a negative role verdict: {:?}",
        observation.look()
    );
    assert_eq!(
        observation.recorded_instance, None,
        "no instance may be paired with a role read that did not agree with one"
    );
}

#[test]
fn an_empty_transport_orphan_set_still_reads_the_current_registrations() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        // Nothing registered: the restart may go on.
        let after = Cell::new(0);
        if crate::runtime::kill_confirmed_orphan_transports_with(
            &[],
            &crate::runtime::slot_worker_observation(),
            |_| crate::runtime::SignalAttempt::Sent,
        )
        .is_ok() {
            after.set(after.get() + 1);
        }
        assert_eq!(after.get(), 1, "no registration is no reason to stop");

        // A transport registered while the first-round set stayed empty:
        // it is the live owner, and the caller must not go on.
        let late = world.start(crate::runtime::Role::Transport, &[], &world.home());
        std::fs::write(crate::runtime::pid_file_path(), format!("{}\n", late.pid())).unwrap();
        let signalled = Cell::new(0);
        let after = Cell::new(0);
        match crate::runtime::kill_confirmed_orphan_transports_with(
            &[],
            &crate::runtime::slot_worker_observation(),
            |_| {
                signalled.set(signalled.get() + 1);
                crate::runtime::SignalAttempt::Sent
            },
        ) {
            Ok(()) => after.set(after.get() + 1),
            Err(reason) => assert!(reason.contains("registered"), "{reason}"),
        }
        assert_eq!(after.get(), 0, "the holder and spawn steps never ran");
        assert_eq!(signalled.get(), 0, "nothing was signalled");
        assert!(late.alive(), "the registered transport is not an orphan");
        assert_eq!(
            std::fs::read_to_string(crate::runtime::pid_file_path()).unwrap().trim(),
            late.pid().to_string(),
            "its record was kept"
        );
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();

        // An unreadable transport record is ownership that cannot be
        // told, not an empty slot.
        std::fs::create_dir(crate::runtime::pid_file_path()).unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_transports_with(
            &[],
            &crate::runtime::slot_worker_observation(),
            |_| crate::runtime::SignalAttempt::Sent,
        )
        .expect_err("an unreadable transport record stops the sweep");
        assert!(refused.contains("cannot be read"), "{refused}");
        std::fs::remove_dir(crate::runtime::pid_file_path()).unwrap();

        // A worker registration is bound to the observation that made
        // it visible: one the FIRST look did not see is new and stops
        // the sweep, while the same record seen by that look is the
        // worker the restart set out to sweep.
        let worker = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        let before_the_record = crate::runtime::slot_worker_observation();
        assert!(
            before_the_record.recorded_pid.is_none(),
            "the first look saw no worker record"
        );
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", worker.pid()),
        )
        .unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_transports_with(
            &[],
            &before_the_record,
            |_| crate::runtime::SignalAttempt::Sent,
        )
        .expect_err("a worker the first look did not see is a new registration");
        assert!(refused.contains("worker"), "{refused}");
        crate::runtime::kill_confirmed_orphan_transports_with(
            &[],
            &crate::runtime::slot_worker_observation(),
            |_| crate::runtime::SignalAttempt::Sent,
        )
        .expect("the first look's unchanged worker registration is not new");
        assert!(worker.alive(), "no worker was signalled");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();

        drop(late);
        drop(worker);
    });
}

/// issue #16, r17 review (finding 2): the role reading shows the command
/// line and the instance comparison shows pid + start time; neither
/// knows the installation. A process that re-exec'd can keep its start
/// time while its OMT_DIR/HOME change, so the signal-time check must
/// include the scope. A changed scope is positive evidence (skip); a
/// scope that cannot be read, with the candidate alive, stops the sweep
/// with zero targets.
#[test]
fn an_orphan_transport_whose_scope_changed_is_not_signalled() {
    use std::cell::RefCell;
    let world = Installation::new();
    world.with(|| {
        let first = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let confirmed = crate::runtime::orphan_transport_snapshots();
        assert_eq!(confirmed.len(), 1);

        // Scope changed while the restart waited: left alone.
        let signalled = RefCell::new(Vec::new());
        crate::runtime::kill_confirmed_orphan_transports_scoped(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/other-install/.omt".to_string()),
            |pid| {
                assert_eq!(pid, first.pid());
                Some("/elsewhere/.omt".to_string())
            },
        )
        .expect("a candidate of another installation is skipped, not refused");
        assert!(signalled.borrow().is_empty(), "another installation's transport is not signalled");
        assert!(first.alive());

        // The candidate's scope cannot be read while it is alive.
        let signalled = RefCell::new(Vec::new());
        let refused = crate::runtime::kill_confirmed_orphan_transports_scoped(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |_| None,
        )
        .expect_err("an alive candidate whose scope cannot be read stops the sweep");
        assert!(refused.contains("cannot be told"), "{refused}");
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        assert!(first.alive(), "the unverifiable transport was not signalled");

        // Our own scope cannot be read either: same answer.
        let signalled = RefCell::new(Vec::new());
        let refused = crate::runtime::kill_confirmed_orphan_transports_scoped(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || None,
            |_| Some("/ours/.omt".to_string()),
        )
        .expect_err("without our own scope no candidate can be confirmed");
        assert!(refused.contains("cannot be told"), "{refused}");
        assert!(signalled.borrow().is_empty(), "nothing was signalled");

        drop(first);
    });
}

/// issue #16, r18 review (finding 3): the sweep's scope string gives
/// `OMT_DIR` precedence for every role, but the holder and the transport
/// keep their records under `HOME` (`Role::record_directory_from`). Two
/// installations may share a launcher directory through `OMT_DIR` and
/// still write into different profiles: the scope strings are equal,
/// the record directories are not. The real processes below carry such
/// an environment; the candidate collection and the signal-time check
/// must both consult the role's OWN directory rule — not two injected
/// strings that already agree.
#[test]
fn a_shared_omt_dir_does_not_make_another_profiles_records_ours() {
    use std::os::unix::ffi::OsStrExt;
    let world = Installation::new();
    world.with(|| {
        let other_home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(other_home.path().join(".omt")).unwrap();
        let omt_dir = world.home().join(".omt");
        let slot = omt_common::paths::omtc_run_path();

        let start = |line: &str| {
            let mut command = std::process::Command::new(&slot);
            command
                .arg(line)
                .current_dir(world.scripts.path())
                .env("HOME", other_home.path())
                .env("OMT_DIR", &omt_dir)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let child = command.spawn().expect("a stand-in of another profile");
            let child = crate::runtime::ChildGuard::new(child);
            let pid = child.id();
            let expected: Vec<Vec<u8>> =
                std::iter::once(slot.as_os_str().as_bytes().to_vec())
                    .chain([line.as_bytes().to_vec()])
                    .collect();
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs(10);
            while argv_of(pid).as_deref() != Some(expected.as_slice()) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the stand-in never took its command line"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            child
        };

        // The scope strings DO agree: OMT_DIR is the launcher directory
        // both installations share.
        let transport = start("start");
        let pid = transport.id();
        assert_eq!(
            crate::runtime::instance_scope_of(pid).as_deref(),
            crate::runtime::own_instance_scope().as_deref(),
            "the shared OMT_DIR makes the coarse scope equal"
        );
        assert!(
            matches!(
                crate::runtime::record_directory_is_ours(pid, crate::runtime::Role::Transport),
                Err(crate::runtime::EvidenceError::NotThisRole(_))
            ),
            "the transport's own rule (HOME) names another directory"
        );
        assert!(
            crate::runtime::orphan_transport_snapshots().is_empty(),
            "the shared scope is not enough to make it an orphan here"
        );
        let snapshot = crate::runtime::ProcessSnapshot::of(pid);
        crate::runtime::kill_confirmed_orphan_transports(
            &[snapshot],
            &crate::runtime::slot_worker_observation(),
        )
        .expect("another profile's transport is left alone, not refused");
        // A reversed check sends SIGKILL; give it time to land so the
        // assertion below reads the effect, not the race.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            crate::runtime::process_liveness(pid),
            crate::runtime::ProcessLiveness::Alive,
            "the signal-time check uses the role's own directory too"
        );

        // The holder's rule is HOME as well.
        let holder = start("pty-holder");
        let holder_pid = holder.id();
        assert!(
            crate::runtime::orphan_holder_snapshots().is_empty(),
            "another profile's holder is not this instance's orphan"
        );
        crate::runtime::kill_confirmed_orphan_holders(&[crate::runtime::ProcessSnapshot::of(holder_pid)])
            .expect("another profile's holder is left alone, not refused");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(
            crate::runtime::process_liveness(holder_pid),
            crate::runtime::ProcessLiveness::Alive,
            "the holder's own record directory decides"
        );
    });
}

#[test]
fn a_candidate_that_leaves_during_the_scope_read_is_skipped_not_refused() {
    use std::cell::RefCell;
    let world = Installation::new();
    world.with(|| {
        // Exited during the environment read.
        let first = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let confirmed = crate::runtime::orphan_transport_snapshots();
        assert_eq!(confirmed.len(), 1);
        let signalled = RefCell::new(Vec::new());
        crate::runtime::kill_confirmed_orphan_transports_scoped(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |pid| {
                // The first liveness and instance reads already passed;
                // now the process goes before its environment can be
                // read.
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(5);
                while crate::runtime::process_liveness(pid) != crate::runtime::ProcessLiveness::Dead {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the candidate did not exit"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                None
            },
        )
        .expect("a candidate that exited is skipped, not refused");
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        drop(first);

        // The number now names another instance: same skip, even with
        // an unreadable environment.
        let successor = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let expected = crate::runtime::ProcessSnapshot {
            pid: successor.pid(),
            instance: crate::runtime::ProcessSnapshot::of(successor.pid())
                .instance
                .map(|instance| instance.wrapping_add(1)),
        };
        let signalled = RefCell::new(Vec::new());
        crate::runtime::kill_confirmed_orphan_transports_scoped(
            &[expected],
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |_| None,
        )
        .expect("an instance that changed is skipped, not refused");
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        assert!(successor.alive(), "another instance is left alone");
        drop(successor);
    });
}

#[test]
fn an_unreadable_transport_role_still_reads_ownership_and_stops() {
    use std::cell::{Cell, RefCell};
    let world = Installation::new();
    world.with(|| {
        let transport = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let expected = crate::runtime::ProcessSnapshot::of(transport.pid());
        let signalled = RefCell::new(Vec::new());
        let scope_reads = Cell::new(0);
        let refused = crate::runtime::kill_confirmed_orphan_transports_deciding(
            &[expected],
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |_| {
                scope_reads.set(scope_reads.get() + 1);
                None
            },
            |_| {
                crate::runtime::SnapshotLook::Unknown(
                    "the command line cannot be read".to_string(),
                )
            },
        )
        .expect_err("an unverifiable role with unknown ownership stops the sweep");
        assert_eq!(scope_reads.get(), 1, "ownership was actually read");
        assert!(refused.contains("cannot be told"), "{refused}");
        assert!(
            refused.contains("no orphan signal was attempted"),
            "the abort carries the count: {refused}"
        );
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        assert!(transport.alive(), "an uncertain process is not signalled");
        drop(transport);
    });
}

#[test]
fn an_unreadable_holder_role_still_reads_ownership_and_stops() {
    use std::cell::{Cell, RefCell};
    let world = Installation::new();
    world.with(|| {
        let holder = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let expected = crate::runtime::ProcessSnapshot::of(holder.pid());
        let signalled = RefCell::new(Vec::new());
        let scope_reads = Cell::new(0);
        let refused = crate::runtime::kill_confirmed_orphan_holders_deciding(
            &[expected],
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |_| {
                scope_reads.set(scope_reads.get() + 1);
                None
            },
            |_| {
                crate::runtime::SnapshotLook::Unknown(
                    "the command line cannot be read".to_string(),
                )
            },
        )
        .expect_err("an unverifiable role with unknown ownership stops the sweep");
        assert_eq!(scope_reads.get(), 1, "ownership was actually read");
        assert!(refused.contains("cannot be told"), "{refused}");
        assert!(
            refused.contains("no orphan signal was attempted"),
            "the abort carries the count: {refused}"
        );
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        assert!(holder.alive(), "an uncertain process is not signalled");
        drop(holder);
    });
}

#[test]
fn an_unreadable_role_does_not_hold_a_replaced_holder_candidate() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        let holder = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let actual = crate::runtime::ProcessSnapshot::of(holder.pid())
            .instance
            .expect("a Linux instance is readable");
        let expected = crate::runtime::ProcessSnapshot {
            pid: holder.pid(),
            instance: Some(actual.wrapping_add(1)),
        };
        let first = expected;
        let calls = Cell::new(0);
        let signalled = Cell::new(0);
        crate::runtime::kill_confirmed_orphan_holders_deciding(
            &[expected],
            |_| {
                signalled.set(signalled.get() + 1);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |_| None,
            |_| {
                let n = calls.get();
                calls.set(n + 1);
                if n == 0 {
                    crate::runtime::SnapshotLook::Running(first)
                } else {
                    crate::runtime::SnapshotLook::Unknown(
                        "the command line cannot be read".to_string(),
                    )
                }
            },
        )
        .expect("a readably different start marker is a successor, not a reason to stop");
        assert_eq!(signalled.get(), 0, "nothing was signalled");
        assert!(holder.alive(), "the successor is left alone");
        drop(holder);
    });
}

#[test]
fn an_unreadable_role_does_not_hold_a_replaced_transport_candidate() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        let transport = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let actual = crate::runtime::ProcessSnapshot::of(transport.pid())
            .instance
            .expect("a Linux instance is readable");
        let expected = crate::runtime::ProcessSnapshot {
            pid: transport.pid(),
            instance: Some(actual.wrapping_add(1)),
        };
        let first = expected;
        let calls = Cell::new(0);
        let signalled = Cell::new(0);
        crate::runtime::kill_confirmed_orphan_transports_deciding(
            &[expected],
            &crate::runtime::slot_worker_observation(),
            |_| {
                signalled.set(signalled.get() + 1);
                crate::runtime::SignalAttempt::Sent
            },
            || Some("/ours/.omt".to_string()),
            |_| None,
            |_| {
                let n = calls.get();
                calls.set(n + 1);
                if n == 0 {
                    crate::runtime::SnapshotLook::Running(first)
                } else {
                    crate::runtime::SnapshotLook::Unknown(
                        "the command line cannot be read".to_string(),
                    )
                }
            },
        )
        .expect("a readably different start marker is a successor, not a reason to stop");
        assert_eq!(signalled.get(), 0, "nothing was signalled");
        assert!(transport.alive(), "the successor is left alone");
        drop(transport);
    });
}

/// issue #16, r18 review (finding 4): an abort after a DELIVERED signal
/// must count what actually happened and must not lose sight of the
/// death. The registration rejection is the transport sweep's other
/// after-partial path; the first candidate is really killed here.
#[test]
fn a_registration_after_a_delivered_signal_reports_the_real_count() {
    use std::cell::RefCell;
    let world = Installation::new();
    world.with(|| {
        let first = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let second = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let confirmed = crate::runtime::orphan_transport_snapshots();
        assert_eq!(confirmed.len(), 2, "the first look captures exactly these two");

        // The delivery of the first signal is followed by a successor's
        // registration: the second candidate's pre-signal check stops
        // the sweep.
        let signalled = RefCell::new(Vec::new());
        let reason = crate::runtime::kill_confirmed_orphan_transports_scoped(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                let attempt = crate::runtime::sigkill_attempt(pid);
                std::fs::write(
                    crate::runtime::pid_file_path(),
                    format!("{}\n", std::process::id()),
                )
                .unwrap();
                attempt
            },
            || Some("/ours/.omt".to_string()),
            |pid| {
                assert_eq!(pid, confirmed[0].pid, "only the first candidate reaches this");
                Some("/ours/.omt".to_string())
            },
        )
        .expect_err("a registration after the first signal stops the sweep");
        assert_eq!(*signalled.borrow(), vec![confirmed[0].pid]);
        assert!(
            reason.contains("1 orphan signal was attempted and delivered"),
            "the message counts the delivered signal: {reason}"
        );
        // The enumeration order is not promised to be the creation
        // order: check the child the
        // sweep ACTUALLY selected (`confirmed[0]`), and only then say
        // which one was left alive.
        let target = if confirmed[0].pid == first.pid() {
            &first
        } else {
            assert_eq!(
                confirmed[0].pid,
                second.pid(),
                "the re-read named one of the two stand-ins"
            );
            &second
        };
        let survivor = if std::ptr::eq(target, &first) {
            &second
        } else {
            &first
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while target.alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            !target.alive(),
            "the delivered signal really ended the transport the sweep selected"
        );
        assert!(survivor.alive(), "the other candidate was not signalled");

        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        drop(first);
        drop(second);
    });
}

/// issue #16, r17 review (finding 3): the parent's tail excluded the
/// CURRENT holder registration. A first-round orphan that registered
/// while the restart waited — or any other holder record — stops the
/// tail before any signal; only an absent record lets it run.
#[test]
fn a_holder_that_registers_before_the_tail_stops_the_sweep() {
    let world = Installation::new();
    world.with(|| {
        let orphan = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let confirmed = crate::runtime::orphan_holder_snapshots();
        assert_eq!(confirmed.len(), 1);

        // The captured process registered after the first look.
        std::fs::write(
            omtc_lib::holder::holder_pid_path(),
            format!("{}\n", orphan.pid()),
        )
        .unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_holders(&confirmed)
            .expect_err("a holder that registered is the live owner, not an orphan");
        assert!(refused.contains("registered"), "{refused}");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(orphan.alive(), "no signal was sent to the registered holder");
        assert_eq!(
            std::fs::read_to_string(omtc_lib::holder::holder_pid_path())
                .unwrap()
                .trim(),
            orphan.pid().to_string(),
            "its record was kept"
        );

        // A record naming another process is an owner too.
        std::fs::write(
            omtc_lib::holder::holder_pid_path(),
            format!("{}\n", std::process::id()),
        )
        .unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_holders(&confirmed)
            .expect_err("another registration stops the sweep");
        assert!(refused.contains("registered"), "{refused}");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(orphan.alive(), "the orphan was not signalled");
        std::fs::remove_file(omtc_lib::holder::holder_pid_path()).unwrap();

        // An unreadable record is ownership that cannot be told.
        std::fs::create_dir(omtc_lib::holder::holder_pid_path()).unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_holders(&confirmed)
            .expect_err("an unreadable record stops the sweep");
        assert!(refused.contains("cannot be read"), "{refused}");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(orphan.alive(), "the orphan was not signalled");
        std::fs::remove_dir(omtc_lib::holder::holder_pid_path()).unwrap();
        drop(orphan);
    });
}

#[test]
fn an_empty_orphan_holder_set_still_stops_for_a_registration() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        let after = Cell::new(0);
        if crate::runtime::kill_confirmed_orphan_holders(&[]).is_ok() {
            after.set(after.get() + 1);
        }
        assert_eq!(after.get(), 1, "no registration, no reason to stop");

        // An old publisher registered after the last look.
        let late = world.start(crate::runtime::Role::Holder, &[], &world.home());
        std::fs::write(
            omtc_lib::holder::holder_pid_path(),
            format!("{}\n", late.pid()),
        )
        .unwrap();
        let after = Cell::new(0);
        match crate::runtime::kill_confirmed_orphan_holders(&[]) {
            Ok(()) => after.set(after.get() + 1),
            Err(reason) => assert!(reason.contains("registered"), "{reason}"),
        }
        assert_eq!(after.get(), 0, "the spawn never ran");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(late.alive(), "the registered holder is not an orphan");
        assert_eq!(
            std::fs::read_to_string(omtc_lib::holder::holder_pid_path())
                .unwrap()
                .trim(),
            late.pid().to_string(),
            "its record was kept"
        );
        std::fs::remove_file(omtc_lib::holder::holder_pid_path()).unwrap();

        // A record that cannot be read is ownership that cannot be
        // told, not an empty slot.
        std::fs::create_dir(omtc_lib::holder::holder_pid_path()).unwrap();
        let refused = crate::runtime::kill_confirmed_orphan_holders(&[])
            .expect_err("an unreadable holder record stops the sweep");
        assert!(refused.contains("cannot be read"), "{refused}");
        std::fs::remove_dir(omtc_lib::holder::holder_pid_path()).unwrap();

        drop(late);
    });
}

#[test]
fn a_first_round_orphan_holder_that_exited_does_not_stop_the_tail() {
    let world = Installation::new();
    world.with(|| {
        let mut orphan = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let confirmed = crate::runtime::orphan_holder_snapshots();
        assert_eq!(confirmed.len(), 1);

        orphan.exit_without_reaping();
        assert_eq!(
            crate::runtime::process_liveness(orphan.pid()),
            crate::runtime::ProcessLiveness::Dead,
            "the stand-in has exited (the zombie still holds its pid)"
        );
        crate::runtime::kill_confirmed_orphan_holders(&confirmed)
            .expect("a candidate that exited is skipped, not refused");
        drop(orphan);
    });
}

/// issue #16, r17 review (finding 3): with more than one candidate, an
/// abort after the first signal used to say "no orphan was ended". The
/// message counts what this sweep already ended.
#[test]
fn the_tail_s_message_counts_what_it_already_ended() {
    let world = Installation::new();
    world.with(|| {
        let first = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let second = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let confirmed = crate::runtime::orphan_holder_snapshots();
        assert_eq!(confirmed.len(), 2);
        let ending = confirmed[0].pid;

        let reason = crate::runtime::kill_confirmed_orphan_holders_with(
            &confirmed,
            crate::runtime::sigkill_attempt,
            || Some("/ours/.omt".to_string()),
            |pid| {
                if pid == ending {
                    Some("/ours/.omt".to_string())
                } else {
                    None
                }
            },
        )
        .expect_err("the second candidate's scope cannot be read");
        assert!(
            reason.contains("1 orphan signal was attempted and delivered"),
            "the message says what was actually done: {reason}"
        );
        assert!(!reason.contains("no orphan signal was attempted"), "{reason}");
        // The one counted signal was really delivered: the stand-in the
        // sweep selected (`confirmed[0]`) is gone. The enumeration order
        // is not promised to be the creation order (issue #16, r19
        // review, finding 5), so the CHILD is chosen by the pid the
        // sweep used, not by the variable named `first`.
        let target = if ending == first.pid() {
            &first
        } else {
            assert_eq!(ending, second.pid(), "the sweep selected one of the two stand-ins");
            &second
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while target.alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            !target.alive(),
            "the delivered signal ended the candidate the sweep selected"
        );

        drop(first);
        drop(second);
    });
}

/// issue #16, r17 review (finding 4): `omtc stop` shares the orphan
/// sweep, which leaves the `worker.pid` process alone. With the
/// transport record lost, a live transport named by that record used to
/// survive a "successful" stop. The report is this predicate; nothing
/// is signalled.
#[test]
fn a_worker_record_naming_a_live_transport_is_reported_and_not_signalled() {
    let world = Installation::new();
    world.with(|| {
        assert_eq!(
            crate::runtime::worker_recorded_transport().expect("no record is a clean answer"),
            None
        );

        let transport = world.start(crate::runtime::Role::Transport, &[], &world.home());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", transport.pid()),
        )
        .unwrap();
        // The transport's own READINESS record is what shows that this
        // process reached the foreground role (issue #16, r22 review,
        // finding 1; r23 review, finding 1). A real transport
        // publishes it after its holder is ensured; the stand-in gets
        // the same record published for it.
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", transport.pid())).unwrap();
        crate::runtime::write_transport_ready_record(transport.pid())
            .expect("the foreground record is published");
        let found = crate::runtime::worker_recorded_transport()
            .expect("a readable record can be judged")
            .expect("a live transport named by worker.pid is reported");
        assert_eq!(found.pid, transport.pid());
        assert!(transport.alive(), "the check signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();

        // issue #16, r18 review (finding 5; r19 review, finding 4): a
        // transport this build SUPPORTS but may not END by (a
        // liberal-only spelling) is a transport that is still running.
        // The report uses the RUNNING role reading, so `stop` says it
        // left THIS transport in place — not that it cannot tell what
        // is running — and still exits unfinished.
        let liberal = world.start(
            crate::runtime::Role::Transport,
            &["--resumed", "--resumed"],
            &world.home(),
        );
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", liberal.pid()),
        )
        .unwrap();
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", liberal.pid())).unwrap();
        crate::runtime::write_transport_ready_record(liberal.pid())
            .expect("the foreground record is published");
        let found = crate::runtime::worker_recorded_transport()
            .expect("an identified transport is not 'cannot be told'")
            .expect("a liberal transport of this installation is still running");
        assert_eq!(found.pid, liberal.pid());
        assert!(liberal.alive(), "the check signals nothing");
        // issue #16, r20 review (finding 4): the line `stop` prints at
        // the end is the one that has to agree with the whole command.
        let left = crate::daemon_ctl::report_a_transport_left_running()
            .expect_err("a live transport left in place is unfinished business");
        assert!(
            left.contains(&format!("a transport (pid {}) is still running", liberal.pid())),
            "{left}"
        );
        assert!(!left.contains("Transport not running"), "{left}");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        drop(liberal);

        // issue #16, r20 review (finding 3): a complete command line
        // the dispatcher maps to a management command is positively
        // NOT a transport, even though the liberal matcher accepts the
        // legacy `terminal daemon …` spelling. It must not be reported
        // as a leftover transport (and nothing is signalled).
        let management =
            world.start_command_line(&["terminal", "daemon", "list"], &world.home());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", management.pid()),
        )
        .unwrap();
        assert_eq!(
            crate::runtime::worker_recorded_transport().unwrap(),
            None,
            "a management command is not a running transport"
        );
        assert!(management.alive(), "the check signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        drop(management);

        // A holder-shaped process in the record is not a transport.
        let holder = world.start(crate::runtime::Role::Holder, &[], &world.home());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", holder.pid()),
        )
        .unwrap();
        assert_eq!(crate::runtime::worker_recorded_transport().unwrap(), None);
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();

        // A record naming a dead process is a stale record, not a
        // running transport.
        let mut gone = std::process::Command::new("bash")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        std::fs::write(omt_common::paths::worker_pid_path(), format!("{gone_pid}\n")).unwrap();
        assert_eq!(crate::runtime::worker_recorded_transport().unwrap(), None);
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();

        // An unreadable record cannot prove there is none.
        std::fs::create_dir(omt_common::paths::worker_pid_path()).unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("an unreadable worker record cannot prove there is none");
        assert!(refused.contains("cannot be read"), "{refused}");
        std::fs::remove_dir(omt_common::paths::worker_pid_path()).unwrap();

        drop(transport);
        drop(holder);
    });
}
