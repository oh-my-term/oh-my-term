use super::*;

/// A restart target is pinned before it
/// is ended — the pin refuses a pid whose instance is not the
/// snapshotted one, and the signals go through the pin. The stand-in
/// is a process of this installation as far as the kernel can tell
///: started from the launcher slot, with
/// exactly the holder's command line, keeping its records under the
/// test's HOME, and named by the holder's record.
#[test]
fn a_restart_target_pins_the_snapshotted_instance_before_it_is_ended() {
    let world = Installation::new();
    world.with(|| {
        let stand_in = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let pid = stand_in.pid();
        std::fs::write(omtc_lib::holder::holder_pid_path(), format!("{pid}\n")).unwrap();
        let snapshot = crate::runtime::holder_snapshot().expect("the record names the stand-in");
        assert_eq!(snapshot.pid, pid);
        let instance = snapshot.instance.expect("a Linux instance is readable");
        let wrong = crate::runtime::ProcessSnapshot {
            pid,
            instance: Some(instance.wrapping_add(1)),
        };
        let refused = crate::runtime::RestartTarget::pinned(&wrong, crate::runtime::Role::Holder).err().unwrap();
        assert!(refused.contains("no longer names the process"), "{refused}");
        let no_instance = crate::runtime::ProcessSnapshot { pid, instance: None };
        assert!(
            crate::runtime::RestartTarget::pinned(&no_instance, crate::runtime::Role::Holder).is_err(),
            "an instance that could not be read refuses too: nothing is ended unverified"
        );
        let target = crate::runtime::RestartTarget::pinned(&snapshot, crate::runtime::Role::Holder)
            .expect("the live stand-in of this installation pins");
        assert_eq!(target.pid(), pid);
        assert_eq!(
            target.end("stand-in holder"),
            crate::runtime::EndResult::Ended,
            "the pinned stand-in ends"
        );
        assert!(
            !crate::runtime::is_process_running(pid),
            "and it is the same process that is gone"
        );
        drop(stand_in);

        // A snapshot of a pid that is already free: pinning refuses (the
        // caller's re-read would have said Ended long before).
        let brief = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let brief_pid = brief.pid();
        std::fs::write(omtc_lib::holder::holder_pid_path(), format!("{brief_pid}\n")).unwrap();
        drop(brief);
        assert!(
            crate::runtime::RestartTarget::pinned(&crate::runtime::ProcessSnapshot::of(brief_pid), crate::runtime::Role::Holder)
                .is_err(),
            "a pid that names no live process pins nothing"
        );
    });
}

#[test]
fn a_pinned_process_is_asked_whether_it_exited_not_its_record() {
    let world = Installation::new();
    world.with(|| {
        let stand_in = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let pid = stand_in.pid();
        std::fs::write(omtc_lib::holder::holder_pid_path(), format!("{pid}\n")).unwrap();
        let snapshot = crate::runtime::holder_snapshot().expect("the record names the stand-in");
        let target = crate::runtime::RestartTarget::pinned(&snapshot, crate::runtime::Role::Holder)
            .expect("the live stand-in of this installation pins");
        assert_eq!(target.exit_state(), crate::runtime::PinnedExit::Running);
        std::fs::remove_file(omtc_lib::holder::holder_pid_path()).unwrap();
        assert_eq!(
            target.exit_state(),
            crate::runtime::PinnedExit::Running,
            "the record is gone, the process is not"
        );
        drop(stand_in);
        assert_eq!(
            target.exit_state(),
            crate::runtime::PinnedExit::Exited,
            "the pinned process itself reports its exit"
        );
        assert_eq!(
            target.end("stand-in holder"),
            crate::runtime::EndResult::AlreadyGone,
            "a process that ended on its own is not \"ended by this restart\""
        );
    });
}

/// issue #16, codex round 13 (finding 6): a process that closed its
/// stdin and exited on its own — but whose parent has NOT reaped it yet
/// — still accepts a SIGTERM (its zombie is there), and the pidfd is
/// ready at once. That must be reported as `AlreadyGone`, not as an end
/// this restart caused. The reverse is pinned by the decision table:
/// a KILL refused with ESRCH after a DELIVERED TERM is `Ended`.
#[test]
fn an_exited_but_unreaped_process_is_not_reported_as_ended_by_this_restart() {
    use crate::runtime::{EndResult, EndStep, PinnedExit};
    let world = Installation::new();
    world.with(|| {
        let mut stand_in = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let pid = stand_in.pid();
        std::fs::write(omtc_lib::holder::holder_pid_path(), format!("{pid}\n")).unwrap();
        let snapshot = crate::runtime::holder_snapshot().expect("the record names the stand-in");
        let target = crate::runtime::RestartTarget::pinned(&snapshot, crate::runtime::Role::Holder)
            .expect("the live stand-in of this installation pins");

        // The child's `read` hits EOF and it exits; the parent keeps the
        // wait right (no `wait()`), so it is a zombie, not reaped.
        drop(stand_in.0.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if target.exit_state() == PinnedExit::Exited {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the stand-in never exited");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            target.end("stand-in holder"),
            EndResult::AlreadyGone,
            "it exited before this restart signalled it, even though it was not reaped"
        );
        // Only now reap it (the guard would too).
        let _ = stand_in.0.wait();
    });

    // The causal table: an exit seen after this restart's TERM — even
    // if only the refused KILL noticed it — is still `Ended`.
    assert_eq!(crate::runtime::end_result_of(EndStep::AlreadyExited), EndResult::AlreadyGone);
    assert_eq!(crate::runtime::end_result_of(EndStep::TermRefused), EndResult::AlreadyGone);
    for step in [EndStep::TermEndedIt, EndStep::KillRefusedAfterTerm, EndStep::KillEndedIt] {
        assert_eq!(crate::runtime::end_result_of(step), EndResult::Ended, "{step:?}");
    }
    assert_eq!(crate::runtime::end_result_of(EndStep::Unconfirmed), EndResult::StillThere);
}

#[test]
fn stop_and_restart_end_only_a_transport_whose_whole_line_checks_out() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        let record = crate::runtime::pid_file_path();

        // A transport the dispatcher runs under arguments the signal
        // path does not accept: refused, record and process kept.
        let liberal = world.start(
            crate::runtime::Role::Transport,
            &["--resumed", "--resumed"],
            &world.home(),
        );
        std::fs::write(&record, format!("{}\n", liberal.pid())).unwrap();
        assert!(
            matches!(
                crate::runtime::daemon_termination_look(),
                crate::runtime::SnapshotLook::Unknown(ref why) if why.contains("does not end by")
            ),
            "the stop/restart look is not the liberal one"
        );
        let calls = Cell::new(Vec::new());
        let refused = crate::runtime::end_transport_if_authorized(
            &crate::runtime::ProcessSnapshot::of(liberal.pid()),
            |snapshot| {
                calls.set(vec![snapshot.pid]);
                Ok(crate::runtime::EndResult::Ended)
            },
        )
        .expect_err("a liberal-only transport is not ended");
        assert!(refused.contains("does not end by"), "{refused}");
        assert_eq!(calls.into_inner(), Vec::<u32>::new(), "no signal was authorized");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            liberal.pid().to_string(),
            "the refused transport keeps its record"
        );
        assert!(liberal.alive());

        // A live process that is not a transport at all: not ended
        // either, and its record is not touched.
        let plain = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("a live non-transport");
        let plain = crate::runtime::ChildGuard::new(plain);
        std::fs::write(&record, format!("{}\n", plain.id())).unwrap();
        let calls = Cell::new(0);
        assert!(
            crate::runtime::end_transport_if_authorized(
                &crate::runtime::ProcessSnapshot::of(plain.id()),
                |_| {
                    calls.set(calls.get() + 1);
                    Ok(crate::runtime::EndResult::Ended)
                }
            )
            .is_err()
        );
        assert_eq!(calls.get(), 0);
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            plain.id().to_string()
        );

        // The exact line authorizes exactly one call to the double —
        // with the snapshot the caller read.
        let exact = world.start(crate::runtime::Role::Transport, &[], &world.home());
        std::fs::write(&record, format!("{}\n", exact.pid())).unwrap();
        assert!(matches!(
            crate::runtime::daemon_termination_look(),
            crate::runtime::SnapshotLook::Running(_)
        ));
        let snapshot = crate::runtime::ProcessSnapshot::of(exact.pid());
        let calls = Cell::new(Vec::new());
        crate::runtime::end_transport_if_authorized(&snapshot, |snapshot| {
            calls.set(vec![snapshot.pid]);
            Ok(crate::runtime::EndResult::Ended)
        })
        .expect("the exact transport is ended");
        assert_eq!(calls.into_inner(), vec![exact.pid()]);

        // The SAME number after the instance changed hands is not the
        // snapshot's process — even when the line is still exact.
        let recycled = crate::runtime::ProcessSnapshot {
            pid: exact.pid(),
            instance: snapshot.instance.map(|instance| instance.wrapping_add(1)),
        };
        let calls = Cell::new(0);
        let refused = crate::runtime::end_transport_if_authorized(&recycled, |_| {
            calls.set(calls.get() + 1);
            Ok(crate::runtime::EndResult::Ended)
        })
        .expect_err("another instance behind the number is not ended");
        assert!(refused.contains("no longer names the process"), "{refused}");
        assert_eq!(calls.get(), 0, "nothing was signalled");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            exact.pid().to_string(),
            "and the record is still where it was"
        );
        assert!(exact.alive(), "the stand-in was not signalled");
        drop(exact);
    });
}

#[test]
fn a_refused_transport_step_keeps_the_record_and_lets_nothing_follow() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        let record = crate::runtime::pid_file_path();
        let liberal = world.start(
            crate::runtime::Role::Transport,
            &["--resumed", "--resumed"],
            &world.home(),
        );
        std::fs::write(&record, format!("{}\n", liberal.pid())).unwrap();
        let terminated = Cell::new(0);
        let after = Cell::new(0);
        let outcome = crate::daemon_ctl::look_and_end_tracked_transport(|_| {
            terminated.set(terminated.get() + 1);
            Ok(crate::runtime::EndResult::Ended)
        });
        if outcome.is_ok() {
            after.set(after.get() + 1);
        }
        assert!(outcome.is_err(), "a liberal-only transport is refused");
        assert_eq!(terminated.get(), 0, "the termination double was not called");
        assert_eq!(after.get(), 0, "no action after a refusal ran");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            liberal.pid().to_string(),
            "the record is still where it was"
        );
        assert!(liberal.alive());
        drop(liberal);

        // A confirmed end: one call, with the snapshotted process, and
        // the record goes because it still names it.
        let exact = world.start(crate::runtime::Role::Transport, &[], &world.home());
        std::fs::write(&record, format!("{}\n", exact.pid())).unwrap();
        let seen = Cell::new(None);
        let ended = crate::daemon_ctl::look_and_end_tracked_transport(|snapshot| {
            seen.set(Some(snapshot.pid));
            Ok(crate::runtime::EndResult::Ended)
        })
        .expect("the exact transport passes the step");
        assert_eq!(ended.map(|snapshot| snapshot.pid), Some(exact.pid()));
        assert_eq!(seen.get(), Some(exact.pid()));
        assert!(!record.exists(), "a record naming the ended process is settled");
        drop(exact);

        // The termination could not confirm the exit: the record stays.
        let exact = world.start(crate::runtime::Role::Transport, &[], &world.home());
        std::fs::write(&record, format!("{}\n", exact.pid())).unwrap();
        let outcome = crate::daemon_ctl::look_and_end_tracked_transport(|_| {
            Ok(crate::runtime::EndResult::StillThere)
        });
        assert!(outcome.is_err(), "an unconfirmed exit stops the step");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            exact.pid().to_string(),
            "the record of an unconfirmed end is kept"
        );
        drop(exact);
    });
}

#[test]
fn an_absent_transport_is_re_judged_before_the_restart_goes_on() {
    use std::cell::Cell;
    let world = Installation::new();
    world.with(|| {
        let record = crate::runtime::pid_file_path();

        // Still absent: no record. The re-check passes and the caller's
        // next step may run.
        let after = Cell::new(0);
        let outcome = crate::daemon_ctl::restart_transport_step(
            || Ok(None),
            || crate::runtime::clear_transport_record_after_restart(None),
        );
        assert!(outcome.is_ok(), "an empty record is a confirmed absence");
        if outcome.is_ok() {
            after.set(after.get() + 1);
        }
        assert_eq!(after.get(), 1, "the restart goes on after a confirmed absence");

        // Changed hands: the look said absent, and a transport
        // registered before the re-check. The phase stops and the
        // caller's next step (the orphan sweep, the spawn) never runs.
        let late = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let pid = late.pid();
        let after = Cell::new(0);
        let outcome = crate::daemon_ctl::restart_transport_step(
            || {
                std::fs::write(&record, format!("{pid}\n")).unwrap();
                Ok(None)
            },
            || crate::runtime::clear_transport_record_after_restart(None),
        );
        if outcome.is_ok() {
            after.set(after.get() + 1);
        }
        assert!(outcome.is_err(), "a transport that registered meanwhile stops the restart");
        let reason = outcome.err().unwrap();
        assert!(reason.contains("is a transport now"), "{reason}");
        assert_eq!(after.get(), 0, "nothing after the phase ran");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            pid.to_string(),
            "the successor's record is still where it was"
        );
        assert!(late.alive(), "the successor was not signalled");
        drop(late);
    });
}

/// issue #16, r14 review (finding 2): the `worker.pid` sweep behind
/// `omtc restart` is not a signal by number. Only a worker the role
/// evidence accepts is pinned and ended; a liberal line (a worker shape
/// the dispatcher runs, but not one this build ends by) keeps its
/// record and stops the sweep; a positively other process is left alone.
#[test]
fn the_slot_worker_sweep_ends_only_a_verified_worker() {
    let world = Installation::new();
    world.with(|| {
        let record = omt_common::paths::worker_pid_path();

        let liberal = world.start(
            crate::runtime::Role::SlotWorker,
            &["--resumed", "--resumed"],
            &world.home(),
        );
        std::fs::write(&record, format!("{}\n", liberal.pid())).unwrap();
        let refused = crate::runtime::sweep_stale_slot_worker(None, None)
            .expect_err("the slot worker's own evidence does not accept a liberal line");
        assert!(refused.contains("cannot be judged"), "{refused}");
        assert!(liberal.alive(), "nothing was signalled");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            liberal.pid().to_string(),
            "the worker's record was kept"
        );
        drop(liberal);

        let exact = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(&record, format!("{}\n", exact.pid())).unwrap();
        let first = crate::runtime::slot_worker_look()
            .snapshot()
            .expect("the exact worker is the first look's");
        crate::runtime::sweep_stale_slot_worker(Some(first), None)
            .expect("the verified worker is swept");
        assert!(!exact.alive(), "the pinned worker ended");
        assert!(!record.exists(), "and its record went with it");
        drop(exact);

        // A live process that is positively NOT this worker: nothing to
        // end, and its record is not ours to remove either.
        let plain = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("a live non-worker");
        let mut plain = crate::runtime::ChildGuard::new(plain);
        std::fs::write(&record, format!("{}\n", plain.id())).unwrap();
        crate::runtime::sweep_stale_slot_worker(None, None)
            .expect("a foreign process is not a worker");
        assert!(plain.try_wait().unwrap().is_none(), "it was left alone");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            plain.id().to_string(),
            "the record was left alone"
        );
    });
}

/// issue #16, r15 review (finding 4): without a pin the record
/// may be settled only on a RELIABLE death. A refused signal (EPERM)
/// and a liveness query that could not be answered are both "not
/// confirmed": `StillThere`, never `Ended`. Only a signal this command
/// actually sent makes the exit its own.
#[test]
fn a_restricted_probe_or_a_failed_signal_is_not_a_confirmed_end() {
    use crate::runtime::{EndResult, ProcessLiveness, SignalAttempt};
    let failed = || {
        SignalAttempt::Failed(std::io::Error::from_raw_os_error(libc::EPERM))
    };
    assert_eq!(
        crate::runtime::end_result_without_pin(&SignalAttempt::Sent, None, ProcessLiveness::Dead),
        EndResult::Ended
    );
    assert_eq!(
        crate::runtime::end_result_without_pin(&SignalAttempt::Gone, None, ProcessLiveness::Dead),
        EndResult::AlreadyGone
    );
    // EPERM on both signals: no signal reached it, so even a death the
    // probe reports is not this command's doing.
    assert_eq!(
        crate::runtime::end_result_without_pin(&failed(), Some(&failed()), ProcessLiveness::Dead),
        EndResult::AlreadyGone
    );
    // EPERM on the probe (Alive) or an unanswerable probe (Unknown):
    // the record must stay.
    assert_eq!(
        crate::runtime::end_result_without_pin(&failed(), Some(&failed()), ProcessLiveness::Alive),
        EndResult::StillThere
    );
    assert_eq!(
        crate::runtime::end_result_without_pin(&SignalAttempt::Sent, None, ProcessLiveness::Unknown),
        EndResult::StillThere
    );
    assert_eq!(
        crate::runtime::end_result_without_pin(
            &SignalAttempt::Sent,
            Some(&failed()),
            ProcessLiveness::Alive
        ),
        EndResult::StillThere
    );
    // A TERM that landed, an escalation refused, and a final dead
    // process: the TERM is still this command's.
    assert_eq!(
        crate::runtime::end_result_without_pin(
            &SignalAttempt::Sent,
            Some(&SignalAttempt::Gone),
            ProcessLiveness::Dead
        ),
        EndResult::Ended
    );
}

#[test]
fn a_worker_that_appears_or_replaces_the_first_is_not_the_restarts_to_end() {
    let world = Installation::new();
    world.with(|| {
        let record = omt_common::paths::worker_pid_path();

        // Appeared: the first look saw no worker; one is there now.
        let late = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(&record, format!("{}\n", late.pid())).unwrap();
        let refused = crate::runtime::sweep_stale_slot_worker(None, None)
            .expect_err("a worker that appeared after the first look is not swept");
        assert!(refused.contains("appeared"), "{refused}");
        assert!(late.alive(), "the new worker was not signalled");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            late.pid().to_string(),
            "its record was kept"
        );
        drop(late);

        // Replaced: the first look's worker is gone, another worker is
        // there under the same record.
        let first = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(&record, format!("{}\n", first.pid())).unwrap();
        let first_snapshot = crate::runtime::slot_worker_look()
            .snapshot()
            .expect("the first worker is the first look's");
        let replacement = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(&record, format!("{}\n", replacement.pid())).unwrap();
        let refused =
            crate::runtime::sweep_stale_slot_worker(Some(first_snapshot), None)
                .expect_err("a worker that replaced the first look's is not swept");
        assert!(refused.contains("changed"), "{refused}");
        assert!(replacement.alive(), "the successor was not signalled");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            replacement.pid().to_string(),
            "its record was kept"
        );
        drop(first);
        drop(replacement);
    });
}

#[test]
fn a_recycled_transport_number_is_not_taken_for_the_worker_already_handled() {
    let world = Installation::new();
    world.with(|| {
        let record = omt_common::paths::worker_pid_path();
        let worker = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(&record, format!("{}\n", worker.pid())).unwrap();
        let snapshot = crate::runtime::slot_worker_look()
            .snapshot()
            .expect("the worker is there");
        let recycled = crate::runtime::ProcessSnapshot {
            pid: snapshot.pid,
            instance: snapshot.instance.map(|instance| instance.wrapping_add(1)),
        };
        crate::runtime::sweep_stale_slot_worker(Some(snapshot), Some(recycled))
            .expect("a number without the instance is not the process that was ended");
        assert!(!worker.alive(), "the worker itself was ended");
        assert!(!record.exists(), "and its record went with it");
        drop(worker);
    });
}

/// issue #16, r15 review (finding 3) and r16 review (finding 5): the
/// launcher calls any live process running the slot's own file its
/// worker and exits 0. That view gates the start only where `omtc
/// start` really passes through the launcher (Windows). Linux spawns
/// the transport directly, so a live slot-file process that is NOT a
/// transport is positively not the worker there: it does not stop the
/// restart, and nothing is signalled or removed.
#[test]
fn a_live_slot_file_process_that_is_not_a_transport_does_not_gate_linux() {
    use std::os::unix::ffi::OsStrExt;
    let world = Installation::new();
    world.with(|| {
        let record = omt_common::paths::worker_pid_path();
        let slot = omt_common::paths::omtc_run_path();
        let mut command = std::process::Command::new(&slot);
        command
            .args(["-c", "read -r __"])
            .current_dir(world.scripts.path())
            .env("HOME", world.home())
            .env_remove("OMT_DIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let child = command.spawn().expect("a slot-file process of another shape");
        let mut child = crate::runtime::ChildGuard::new(child);
        let pid = child.id();
        let expected: Vec<Vec<u8>> = std::iter::once(slot.as_os_str().as_bytes().to_vec())
            .chain(["-c", "read -r __"].iter().map(|arg| arg.as_bytes().to_vec()))
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while argv_of(pid).as_deref() != Some(expected.as_slice()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the slot-file stand-in never took its argv"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::write(&record, format!("{pid}\n")).unwrap();

        // Linux has no launcher gate: the strong evidence already
        // proved this is not a transport, so the record is not a
        // worker's and the restart is not stopped by it.
        assert!(
            matches!(crate::runtime::slot_worker_look(), crate::runtime::SnapshotLook::Absent),
            "a live slot-file process of another shape is not the worker on Linux"
        );
        crate::runtime::sweep_stale_slot_worker(None, None)
            .expect("nothing in the record is a worker to sweep");
        assert!(child.try_wait().unwrap().is_none(), "it was not signalled");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            pid.to_string(),
            "its record was kept"
        );
    });
}

#[test]
fn only_a_launcher_platform_turns_the_weak_slot_view_into_a_start_conflict() {
    use crate::runtime::{RoleReading, SlotImageRelation, slot_file_process_reading};
    let pid = 4242;
    for relation in [
        SlotImageRelation::Same,
        SlotImageRelation::Different,
        SlotImageRelation::Unknown("the slot cannot be read".to_string()),
    ] {
        assert!(
            matches!(
                slot_file_process_reading(pid, "reason", relation, false),
                RoleReading::NotRole
            ),
            "where start does not pass the launcher, its view decides nothing"
        );
    }
    assert!(matches!(
        slot_file_process_reading(pid, "reason", SlotImageRelation::Same, true),
        RoleReading::Unknown(why) if why.contains("will not start another")
    ));
    assert!(matches!(
        slot_file_process_reading(pid, "reason", SlotImageRelation::Different, true),
        RoleReading::NotRole
    ));
    assert!(matches!(
        slot_file_process_reading(
            pid,
            "reason",
            SlotImageRelation::Unknown("the slot cannot be read".to_string()),
            true
        ),
        RoleReading::Unknown(why) if why.contains("cannot be told")
    ));
}

#[test]
fn only_holders_confirmed_before_the_wait_are_ended_at_the_tail() {
    let world = Installation::new();
    world.with(|| {
        assert!(
            crate::runtime::orphan_holder_snapshots().is_empty(),
            "the test installation starts with no orphan holder"
        );

        // Appeared after the first capture: nothing in that set names
        // it, so the tail leaves it running.
        let late = world.start(crate::runtime::Role::Holder, &[], &world.home());
        crate::runtime::kill_confirmed_orphan_holders(&[])
            .expect("an empty first-round set has nothing to refuse");
        // Give a (wrong) SIGKILL time to show; otherwise the assertion
        // can pass before the signal is delivered.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(late.alive(), "a holder the first look did not see is not swept");

        // Confirmed at the first look, still the same instance at the
        // tail: it is the orphan the restart may end.
        let confirmed = crate::runtime::orphan_holder_snapshots();
        assert_eq!(confirmed.len(), 1, "the visible orphan holder is confirmed");
        crate::runtime::kill_confirmed_orphan_holders(&confirmed)
            .expect("the same instance is still the orphan");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while late.alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!late.alive(), "the confirmed orphan is ended");
        drop(late);

        // The same number with another instance is not the confirmed
        // process and is left alone.
        let successor = world.start(crate::runtime::Role::Holder, &[], &world.home());
        let now = crate::runtime::orphan_holder_snapshots();
        assert_eq!(now.len(), 1);
        let wrong = crate::runtime::ProcessSnapshot {
            pid: now[0].pid,
            instance: now[0].instance.map(|instance| instance.wrapping_add(1)),
        };
        crate::runtime::kill_confirmed_orphan_holders(&[wrong])
            .expect("an instance that changed is skipped, not refused");
        assert!(successor.alive(), "an instance that changed is not ended");
        drop(successor);
    });
}

/// issue #16, r16 review (finding 1): the transport sweep is bound to
/// the set captured at the restart's FIRST look, and the CURRENT
/// records are read before each signal. A transport that appeared
/// after the capture is not a candidate; a transport or launcher
/// worker that registered meanwhile is the live owner and stops the
/// sweep before any signal (the caller then stops the restart before
/// the holder and the spawn).
#[test]
fn the_transport_sweep_is_bound_to_the_first_look_and_current_records() {
    use std::cell::RefCell;
    let world = Installation::new();
    world.with(|| {
        assert!(
            crate::runtime::orphan_transport_snapshots().is_empty(),
            "the test installation starts with no orphan transport"
        );

        // A recorded launcher worker runs the same `omtc-run start`
        // line as a transport. It is registered, not an orphan: the
        // worker sweep judges it, and the transport sweep must not
        // take it (and refuse its own restart) as a candidate.
        let recorded_worker = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", recorded_worker.pid()),
        )
        .unwrap();
        assert!(
            crate::runtime::orphan_transport_snapshots().is_empty(),
            "a registered launcher worker is not an orphan transport"
        );
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        drop(recorded_worker);

        let first = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let confirmed = crate::runtime::orphan_transport_snapshots();
        assert_eq!(confirmed.len(), 1, "the visible orphan transport is captured");
        let late = world.start(crate::runtime::Role::Transport, &[], &world.home());

        let signalled = RefCell::new(Vec::new());
        crate::runtime::kill_confirmed_orphan_transports_with(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            })
        .expect("no registration appeared");
        assert_eq!(
            *signalled.borrow(),
            vec![first.pid()],
            "only the first look's transport is a target"
        );
        assert!(late.alive(), "a transport outside the first look was not signalled");

        // The captured transport registered while the restart waited:
        // it is the live owner now, not an orphan.
        std::fs::write(crate::runtime::pid_file_path(), format!("{}\n", first.pid())).unwrap();
        let signalled = RefCell::new(Vec::new());
        let refused =
            crate::runtime::kill_confirmed_orphan_transports_with(
            &confirmed,
            &crate::runtime::slot_worker_observation(),
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            })
            .expect_err("a registered transport stops the sweep");
        assert!(refused.contains("registered"), "{refused}");
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        assert!(first.alive(), "the registered transport was not signalled");
        assert_eq!(
            std::fs::read_to_string(crate::runtime::pid_file_path()).unwrap().trim(),
            first.pid().to_string(),
            "its record was kept"
        );
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();

        // A launcher worker that registered meanwhile (a different pid
        // from the first look's record) stops the sweep too.
        let worker = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        let first_worker = crate::runtime::slot_worker_observation();
        assert!(first_worker.recorded_pid.is_none(), "the first look saw no record");
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", worker.pid()),
        )
        .unwrap();
        let signalled = RefCell::new(Vec::new());
        let refused =
            crate::runtime::kill_confirmed_orphan_transports_with(
            &confirmed,
            &first_worker,
            |pid| {
                signalled.borrow_mut().push(pid);
                crate::runtime::SignalAttempt::Sent
            })
            .expect_err("a registered worker stops the sweep");
        assert!(refused.contains("worker"), "{refused}");
        assert!(signalled.borrow().is_empty(), "nothing was signalled");
        assert!(worker.alive(), "the worker was not signalled");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();

        drop(first);
        drop(late);
        drop(worker);
    });
}

#[test]
fn the_no_sweep_platforms_still_read_the_current_registrations() {
    let src = crate::runtime::RUNTIME_SOURCE;
    for (marker, check) in [
        (
            "#[cfg(not(unix))]\npub(crate) fn kill_confirmed_orphan_transports(",
            "transport_registrations_are_still_absent(first_worker, None)",
        ),
        (
            "#[cfg(not(unix))]\npub(crate) fn kill_confirmed_orphan_holders(",
            "holder_registration_is_still_absent(None)",
        ),
    ] {
        let body = src
            .split(marker)
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_else(|| panic!("{marker} is in this file"));
        assert!(
            body.contains(check),
            "the no-sweep stub must run the registration check: {body}"
        );
    }
}
