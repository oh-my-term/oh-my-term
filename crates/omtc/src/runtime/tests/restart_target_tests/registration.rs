use super::*;

/// issue #16, r21 review (finding 3): a command line that dispatches to
/// a transport is not enough to report THIS installation's transport.
/// Another program in the same HOME running `start --resumed` has the
/// same argv, working directory and scope; only its EXECUTABLE tells
/// it apart. The report must not answer `Some` — the dispatch half is
/// `IsRole`, but the program cannot be attributed, so the whole
/// reading is `Unknown` (another omtc copy outside this installation
/// is exactly as unattributable). Nothing is signalled.
#[test]
fn an_unrelated_program_is_not_reported_as_a_transport() {
    let world = Installation::new();
    world.with(|| {
        let program = world.start_foreign_transport();
        assert_eq!(
            crate::runtime::exe_identity_of(program.pid()),
            crate::runtime::ExeIdentity::Other,
            "the stand-in's image is verifiably another program's"
        );
        let cmdline = std::fs::read(format!("/proc/{}/cmdline", program.pid())).unwrap();
        assert_eq!(
            crate::runtime::transport_report_reading_of(program.pid(), &cmdline),
            crate::runtime::RoleReading::IsRole,
            "the arguments alone do dispatch to a transport"
        );
        let reading = crate::runtime::transport_report_reading(program.pid());
        assert!(
            matches!(
                reading,
                crate::runtime::RoleReading::Unknown(ref why)
                    if why.contains("not one of this installation's binaries")
            ),
            "the program's identity is unknown, not a transport: {reading:?}"
        );

        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", program.pid()),
        )
        .unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("an unattributable program is not 'nothing left running'");
        assert!(
            refused.contains("not one of this installation's binaries"),
            "{refused}"
        );
        assert_eq!(
            crate::runtime::process_liveness(program.pid()),
            crate::runtime::ProcessLiveness::Alive,
            "the report signals nothing"
        );
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        drop(program);
    });
}

#[test]
fn a_transport_whose_record_directory_was_moved_is_not_reported_as_none() {
    let world = Installation::new();
    let launcher_dir = tempfile::TempDir::new().unwrap();
    world.with(|| {
        temp_env::with_var("OMT_DIR", Some(launcher_dir.path()), || {
            let transport = world.start_with_omt_dir(
                crate::runtime::Role::Transport,
                &[],
                &world.home(),
                launcher_dir.path(),
            );
            // Both processes share the same scope (OMT_DIR) and HOME;
            // only the transport's RECORD dir is where records used to
            // live under HOME.
            assert_eq!(
                crate::runtime::instance_scope_of(transport.pid()).as_deref(),
                crate::runtime::own_instance_scope().as_deref(),
                "the coarse scope is the same on both sides"
            );
            let record = omt_common::paths::worker_pid_path();
            std::fs::write(&record, format!("{}\n", transport.pid())).unwrap();
            let moved = world.home().join(".omt-moved");
            std::fs::rename(world.home().join(".omt"), &moved).unwrap();
            let refused = crate::runtime::worker_recorded_transport().expect_err(
                "a missing record directory is not a different directory",
            );
            assert!(refused.contains("cannot be told"), "{refused}");
            assert_eq!(
                crate::runtime::process_liveness(transport.pid()),
                crate::runtime::ProcessLiveness::Alive,
                "the report signals nothing"
            );
            // issue #16, r21 review (finding 2): the OLD location is
            // then taken by a regular file. Both processes see the same
            // file at the name; a file is no record directory, so the
            // same report function must answer UNKNOWN again — not
            // "another installation" (the local look used to report a
            // file as `There` while the candidate look folded `ENOTDIR`
            // into `Missing`). Only the file state changes here; the
            // process, HOME, scope and mount view stay the same.
            std::fs::write(world.home().join(".omt"), b"not a directory\n").unwrap();
            let refused = crate::runtime::worker_recorded_transport().expect_err(
                "a regular file where the record directory was is not 'no transport'",
            );
            assert!(refused.contains("not a directory"), "{refused}");
            assert_eq!(
                crate::runtime::process_liveness(transport.pid()),
                crate::runtime::ProcessLiveness::Alive,
                "the report signals nothing"
            );
            std::fs::remove_file(world.home().join(".omt")).unwrap();
            std::fs::remove_file(&record).unwrap();
            std::fs::rename(&moved, world.home().join(".omt")).unwrap();
        })
    });
}

#[test]
fn a_worker_record_that_changes_hands_is_judged_again() {
    use crate::runtime::PidRecordRead;
    let world = Installation::new();
    world.with(|| {
        // The parent stand-in: a live process that is not the slot
        // worker (its image is outside the installation).
        let parent = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("a live non-worker");
        let parent = crate::runtime::ChildGuard::new(parent);
        let parent_pid = parent.id();
        let child = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        let child_pid = child.pid();

        // The handoff: parent pid first, child pid on the re-read.
        let reads = std::cell::Cell::new(0);
        let look = crate::runtime::slot_worker_look_with(|| {
            let n = reads.get();
            reads.set(n + 1);
            PidRecordRead::Pid(if n == 0 { parent_pid } else { child_pid })
        });
        match look {
            crate::runtime::SnapshotLook::Running(snapshot) => assert_eq!(
                snapshot.pid, child_pid,
                "the record's NEW registration is the one judged"
            ),
            other => panic!("a handoff that completed was read as {other:?}"),
        }

        // Still the same absent registration: the negative answer
        // stands (this is the "still absent" side of the same rule).
        let look = crate::runtime::slot_worker_look_with(|| PidRecordRead::Pid(parent_pid));
        assert!(
            matches!(look, crate::runtime::SnapshotLook::Absent),
            "an unchanged non-worker record is absent: {look:?}"
        );

        // A record that turned unreadable while judged is not absent.
        let reads = std::cell::Cell::new(0);
        let look = crate::runtime::slot_worker_look_with(|| {
            let n = reads.get();
            reads.set(n + 1);
            if n == 0 {
                PidRecordRead::Pid(parent_pid)
            } else {
                PidRecordRead::Unreadable("the record cannot be read".to_string())
            }
        });
        assert!(
            matches!(look, crate::runtime::SnapshotLook::Unknown(ref why) if why.contains("changed")),
            "a record that changed to unreadable stops the judgment: {look:?}"
        );

        // A record that never settles is Unknown, never an absence.
        let reads = std::cell::Cell::new(0);
        let look = crate::runtime::slot_worker_look_with(|| {
            let n = reads.get();
            reads.set(n + 1);
            PidRecordRead::Pid(if n % 2 == 0 { parent_pid } else { std::process::id() })
        });
        assert!(
            matches!(look, crate::runtime::SnapshotLook::Unknown(ref why) if why.contains("kept changing")),
            "a record that keeps changing is unknown: {look:?}"
        );
        drop(child);
    });
}

#[test]
fn a_launcher_mid_handoff_is_unknown_when_the_profiles_differ() {
    use std::os::unix::ffi::OsStrExt;
    let world = Installation::new();
    let shared = tempfile::TempDir::new().unwrap();
    let other_home = tempfile::TempDir::new().unwrap();
    // The installation's binaries, in the OMT_DIR both starts share:
    // the slot (the worker's own file) and the install's `omtc.exe`
    // (what the launcher process runs before it spawns the worker).
    let shell = std::fs::read_link(world.home.path().join(".omt").join("omtc-run")).unwrap();
    let slot = shared.path().join("omtc-run");
    std::fs::copy(&shell, &slot).unwrap();
    let launcher = shared.path().join("omtc");
    std::fs::copy(&shell, &launcher).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(world.home.path().to_str().unwrap())),
            ("OMT_DIR", Some(shared.path().to_str().unwrap())),
        ],
        || {
            // The launcher's shape: the slot binary, `start`, a
            // different profile, the SAME absolute OMT_DIR.
            let mut command = std::process::Command::new(&launcher);
            command
                .arg("start")
                .current_dir(world.scripts.path())
                .env("HOME", other_home.path())
                .env("OMT_DIR", shared.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let stand_in = loop {
                match command.spawn() {
                    Ok(child) => break StandIn(child),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(error) => panic!("a launcher-shaped stand-in: {error}"),
                }
            };
            let pid = stand_in.pid();
            let expected: Vec<Vec<u8>> =
                std::iter::once(launcher.as_os_str().as_bytes().to_vec())
                    .chain(std::iter::once(b"start".to_vec()))
                    .collect();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while argv_of(pid).as_deref() != Some(expected.as_slice()) {
                assert!(std::time::Instant::now() < deadline, "the stand-in never took argv");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::fs::write(shared.path().join("worker.pid"), format!("{pid}\n")).unwrap();
            match crate::runtime::slot_worker_look() {
                crate::runtime::SnapshotLook::Unknown(why) => assert!(
                    why.contains("handoff in progress"),
                    "the launcher mid-handoff is not absent: {why}"
                ),
                other => panic!("the launcher mid-handoff was read as {other:?}"),
            }

            // The launcher the user started may carry arguments
            // `cmd_start` really accepts (a repeated `--resumed` is
            // matched with `any`) — the parent's ORIGINAL argv differs
            // from the canonical one the launcher hands to its child.
            // That parent still enters the bootstrap and writes its own
            // pid to worker.pid first; it is a handoff that cannot be
            // excluded, never a positive "not the role" (issue #16,
            // codex round 13, finding 1).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut liberal = std::process::Command::new(&launcher);
            liberal
                .args(["start", "--resumed", "--resumed"])
                .current_dir(world.scripts.path())
                .env("HOME", other_home.path())
                .env("OMT_DIR", shared.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let liberal = loop {
                match liberal.spawn() {
                    Ok(child) => break StandIn(child),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(error) => panic!("a liberal launcher-shaped stand-in: {error}"),
                }
            };
            let liberal_pid = liberal.pid();
            let liberal_argv: Vec<Vec<u8>> =
                std::iter::once(launcher.as_os_str().as_bytes().to_vec())
                    .chain(
                        ["start", "--resumed", "--resumed"]
                            .iter()
                            .map(|arg| arg.as_bytes().to_vec()),
                    )
                    .collect();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while argv_of(liberal_pid).as_deref() != Some(liberal_argv.as_slice()) {
                assert!(std::time::Instant::now() < deadline, "the liberal stand-in never took argv");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::fs::write(shared.path().join("worker.pid"), format!("{liberal_pid}\n"))
                .unwrap();
            match crate::runtime::slot_worker_look() {
                crate::runtime::SnapshotLook::Unknown(why) => assert!(
                    why.contains("publishing the worker"),
                    "the launcher with the user's own arguments is still a handoff: {why}"
                ),
                other => panic!(
                    "the launcher's non-canonical argv was read as {other:?} — it can enter \
                     the bootstrap, so it is not absent"
                ),
            }
            drop(liberal);

            // Control: a process of ANOTHER program with the same
            // shape is positively not the role.
            let mut foreign = std::process::Command::new(world.foreign.path().join("bash"));
            foreign
                .arg("start")
                .current_dir(world.scripts.path())
                .env("HOME", other_home.path())
                .env("OMT_DIR", shared.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let foreign = StandIn(spawn_retrying_busy(&mut foreign, "a foreign stand-in"));
            std::fs::write(
                shared.path().join("worker.pid"),
                format!("{}\n", foreign.pid()),
            )
            .unwrap();
            assert!(
                matches!(crate::runtime::slot_worker_look(), crate::runtime::SnapshotLook::Absent),
                "a foreign program is not a handoff"
            );
        },
    );
}

/// issue #16, r14 review (finding 1): a copy of omtc OUTSIDE the
/// installation can run the launcher sequence in-process against this
/// `OMT_DIR`, writing its own pid to this `worker.pid` before it
/// spawns/execs the slot worker. Its image is not in the installation's
/// list, so the image alone must not read as `NotRole` while a launcher
/// is publishing. The lock is the fact: held -> `Unknown` (defer
/// ending old roles), free -> positively another program.
#[test]
fn a_foreign_image_is_unknown_while_a_launcher_is_publishing() {
    use crate::runtime::foreign_image_handoff_verdict as verdict;
    use crate::runtime::EvidenceError;

    match verdict(Some(false), false, || Ok(true)).expect_err("publishing: cannot exclude") {
        EvidenceError::Unknown(why) => assert!(
            why.contains("another copy of omtc publishing"),
            "{why}"
        ),
        other => panic!("a held launcher lock is an unknown, not a positive verdict: {other:?}"),
    }
    match verdict(Some(false), false, || Ok(false)).expect_err("free: another program") {
        EvidenceError::NotThisRole(why) => {
            assert!(why.contains("no launcher is publishing"), "{why}")
        }
        other => panic!("a free launcher lock leaves the image as positive evidence: {other:?}"),
    }
    match verdict(Some(false), false, || Err("the lock cannot be read".into()))
        .expect_err("cannot ask: unknown")
    {
        EvidenceError::Unknown(why) => assert!(why.contains("cannot be read"), "{why}"),
        other => panic!("an unanswerable lock is unknown: {other:?}"),
    }
    // The installation's own binary keeps the old judgment: exact is
    // the role, a liberal line may be the publisher, unreadable is
    // unknown.
    assert!(verdict(Some(true), true, || Ok(false)).is_ok());
    assert!(matches!(
        verdict(Some(true), false, || Ok(false)),
        Err(EvidenceError::Unknown(_))
    ));
    assert!(matches!(
        verdict(None, true, || Ok(false)),
        Err(EvidenceError::Unknown(_))
    ));
}

#[test]
fn an_outside_launcher_publishing_the_worker_is_unknown() {
    use std::os::unix::ffi::OsStrExt;
    let world = Installation::new();
    let shared = tempfile::TempDir::new().unwrap();
    let other_home = tempfile::TempDir::new().unwrap();
    let shell = std::fs::read_link(world.home.path().join(".omt").join("omtc-run")).unwrap();
    // The copy the user started: outside every installation path, its
    // own image — what the upgrade's image list cannot contain.
    let outside = shared.path().join("outside-omtc");
    std::fs::copy(&shell, &outside).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(world.home.path().to_str().unwrap())),
            ("OMT_DIR", Some(shared.path().to_str().unwrap())),
        ],
        || {
            let mut command = std::process::Command::new(&outside);
            command
                .args(["start", "--resumed", "--resumed"])
                .current_dir(world.scripts.path())
                .env("HOME", other_home.path())
                .env("OMT_DIR", shared.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut child = crate::runtime::ChildGuard::new(spawn_retrying_busy(
                &mut command,
                "an outside launcher stand-in",
            ));
            let pid = child.id();
            let expected: Vec<Vec<u8>> =
                std::iter::once(outside.as_os_str().as_bytes().to_vec())
                    .chain(
                        ["start", "--resumed", "--resumed"]
                            .iter()
                            .map(|arg| arg.as_bytes().to_vec()),
                    )
                    .collect();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while argv_of(pid).as_deref() != Some(expected.as_slice()) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the outside stand-in never took its argv"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::fs::write(shared.path().join("worker.pid"), format!("{pid}\n")).unwrap();

            // The publish window: the same lock the launcher takes.
            let held = omtc_launcher::lock::LauncherLock::try_acquire_with_timeout(
                &shared.path().join("launcher.lock"),
                std::time::Duration::from_millis(100),
            )
            .expect("the launcher lock is free");
            match crate::runtime::slot_worker_look() {
                crate::runtime::SnapshotLook::Unknown(why) => assert!(
                    why.contains("another copy of omtc publishing"),
                    "an outside launcher mid-publish is not absent: {why}"
                ),
                other => panic!("a publishing outside launcher was read as {other:?}"),
            }
            drop(held);
            assert!(
                matches!(crate::runtime::slot_worker_look(), crate::runtime::SnapshotLook::Absent),
                "with no launcher publishing, the foreign image is positively not the role"
            );
            let _ = child.kill();
            let _ = child.wait();
        },
    );
}

#[test]
fn a_process_is_pinned_only_on_three_pieces_of_evidence() {
    use crate::runtime::ProcessSnapshot;
    let world = Installation::new();
    let elsewhere = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(elsewhere.path().join(".omt")).unwrap();
    world.with(|| {
        let record = omtc_lib::holder::holder_pid_path();
        let pin = |pid: u32, role: crate::runtime::Role| {
            crate::runtime::RestartTarget::pinned(&ProcessSnapshot::of(pid), role)
        };

        // The image: the system shell with the holder's command line —
        // a holder as far as the role test goes, another program's binary.
        let foreign = world.start_shell_holder();
        std::fs::write(&record, format!("{}\n", foreign.pid())).unwrap();
        assert!(crate::runtime::holder_snapshot().is_some(), "the snapshot accepts it");
        let refused = pin(foreign.pid(), crate::runtime::Role::Holder).err().unwrap();
        assert!(refused.contains("runs another program's binary"), "{refused}");
        assert!(foreign.alive(), "and it was left alone");
        drop(foreign);

        // The command line: this installation's binary, one argument too
        // many — a prefix match, and not the role.
        let extra = world.start(crate::runtime::Role::Holder, &["extra"], &world.home());
        std::fs::write(&record, format!("{}\n", extra.pid())).unwrap();
        assert!(
            crate::runtime::holder_snapshot().is_none(),
            "the role test is the WHOLE line, not a prefix"
        );
        let refused = pin(extra.pid(), crate::runtime::Role::Holder).err().unwrap();
        assert!(refused.contains("is not exactly a pty-holder's"), "{refused}");
        assert!(extra.alive());
        drop(extra);

        // The record directory: this installation's binary, the exact
        // line — keeping its records under another HOME: another
        // instance's holder, on which a recycled number landed.
        let theirs = world.start(crate::runtime::Role::Holder, &[], elsewhere.path());
        std::fs::write(&record, format!("{}\n", theirs.pid())).unwrap();
        let refused = pin(theirs.pid(), crate::runtime::Role::Holder).err().unwrap();
        assert!(refused.contains("keeps its records in another directory"), "{refused}");
        assert!(theirs.alive());
        drop(theirs);

        // The record: everything in place, but it names another pid.
        let holder_process = world.start(crate::runtime::Role::Holder, &[], &world.home());
        std::fs::write(&record, "999999\n").unwrap();
        let refused = pin(holder_process.pid(), crate::runtime::Role::Holder).err().unwrap();
        assert!(refused.contains("no longer names pid"), "{refused}");
        assert!(holder_process.alive());
        std::fs::write(&record, format!("{}\n", holder_process.pid())).unwrap();
        assert!(
            pin(holder_process.pid(), crate::runtime::Role::Holder).is_ok(),
            "with all three and the record, it pins"
        );
        // …but not as another role: the line is the holder's.
        assert!(pin(holder_process.pid(), crate::runtime::Role::Transport).is_err());
        drop(holder_process);

        // The transport: `start` from the slot, named by its record.
        let transport = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let transport_record = crate::runtime::pid_file_path();
        std::fs::write(&transport_record, format!("{}\n", transport.pid())).unwrap();
        assert!(pin(transport.pid(), crate::runtime::Role::Transport).is_ok(), "the transport of this instance");
        std::fs::write(&transport_record, "4242\n").unwrap();
        let refused = pin(transport.pid(), crate::runtime::Role::Transport).err().unwrap();
        assert!(refused.contains("no longer names pid"), "{refused}");
        assert!(transport.alive());
        drop(transport);
        let longer = world.start(crate::runtime::Role::Transport, &["--resumed", "bogus"], &world.home());
        std::fs::write(&transport_record, format!("{}\n", longer.pid())).unwrap();
        let refused = pin(longer.pid(), crate::runtime::Role::Transport).err().unwrap();
        assert!(refused.contains("is not exactly a transport's"), "{refused}");
        drop(longer);
        // The shape that made the two readings diverge (round 12): a
        // repeated `--resumed` IS a transport the dispatcher runs — its
        // record is kept — and still NOT one this build ends by. The
        // upgrade's pin is the termination authority, so it refuses and
        // leaves the process alive.
        let repeated = world.start(
            crate::runtime::Role::Transport,
            &["--resumed", "--resumed"],
            &world.home(),
        );
        std::fs::write(&transport_record, format!("{}\n", repeated.pid())).unwrap();
        assert!(
            matches!(
                crate::runtime::daemon_termination_look(),
                crate::runtime::SnapshotLook::Unknown(ref why) if why.contains("does not end by")
            ),
            "stop/restart keep the record of a transport they may not end"
        );
        let refused = pin(repeated.pid(), crate::runtime::Role::Transport).err().unwrap();
        assert!(refused.contains("is not exactly a transport's"), "{refused}");
        assert!(repeated.alive(), "the upgrade signalled nothing");
        drop(repeated);

        // The launcher's worker: `start` from the slot, named by
        // `worker.pid` — and only while the slot holds the very file it
        // runs (a slot replaced underneath it is not what it runs).
        let worker = world.start(crate::runtime::Role::SlotWorker, &[], &world.home());
        let worker_record = omt_common::paths::worker_pid_path();
        std::fs::write(&worker_record, format!("{}\n", worker.pid())).unwrap();
        assert!(pin(worker.pid(), crate::runtime::Role::SlotWorker).is_ok(), "the worker of this slot");
        let slot = omt_common::paths::omtc_run_path();
        std::fs::remove_file(&slot).unwrap();
        std::fs::write(&slot, "not a program").unwrap();
        // A worker whose image is this installation's through another
        // of its paths — the install's own `omtc` — while the slot holds
        // another file: the role's own check refuses it.
        std::os::unix::fs::symlink(
            world.foreign.path().join("bash"),
            world.home.path().join(".omt").join("omtc"),
        )
        .unwrap();
        let other_worker = world.start_at(
            &omt_common::paths::omt_dir().join("omtc"),
            crate::runtime::Role::SlotWorker,
            &[],
            &world.home(),
        );
        std::fs::write(&worker_record, format!("{}\n", other_worker.pid())).unwrap();
        let refused = pin(other_worker.pid(), crate::runtime::Role::SlotWorker).err().unwrap();
        assert!(refused.contains("does not run the launcher slot's own file"), "{refused}");
        assert!(other_worker.alive());
    });
}

/// The whole line, for a transport:
/// the spellings omtc really starts one with, and nothing that merely
/// starts like them — read off the kernel's record of a command line
/// too. This is the SIGNAL-authorizing predicate; the liberal one the
/// reclaim path uses is tested right below.
#[test]
fn a_transport_s_command_line_is_judged_on_the_whole_line() {
    use crate::runtime::transport_args_are_exact as exact;
    for line in [
        vec!["omtc", "start"],
        vec!["omtc", "start", "--resumed"],
        vec!["/home/u/.omt/omtc-run", "takeover"],
        vec!["omtc", "takeover", "--keep-holder"],
        vec!["omtc", "terminal", "daemon"],
        vec!["omtc", "terminal", "takeover"],
        // The supported identity option: anywhere after the role words, with its path.
        vec!["omtc", "start", "--identity", "/example/id"],
        vec!["omtc", "start", "--resumed", "--identity", "/example/id"],
        vec!["omtc", "start", "--identity", "/example/id", "--resumed"],
        vec!["omtc-run", "takeover", "--identity", "/example/id", "--keep-holder"],
        // The pre-3.43 takeover ignored its tail; `[--identity <path>]`
        // was its documented option.
        vec!["omtc", "terminal", "takeover", "--identity", "/example/id"],
        // A dangling `--identity` is ignored by the transport's reader
        // and the process still runs.
        vec!["omtc", "start", "--identity"],
    ] {
        assert!(exact(&line), "{line:?}");
    }
    for line in [
        vec!["omtc", ""],
        vec!["omtc", "start", "bogus"],
        vec!["omtc", "start", "bogus", "--resumed"],
        vec!["omtc", "start", "--resumed", "--resumed"],
        vec!["omtc", "startx"],
        vec!["omtc", "terminal"],
        vec!["omtc", "terminal", "daemon", "x"],
        // The pre-3.43 daemon with a tail was usage and exit 1 — never
        // a transport, whatever followed.
        vec!["omtc", "terminal", "daemon", "--identity", "/example/id"],
        vec!["omtc", "terminal", "takeover", "--keep-holder"],
        vec!["", "start"],
        vec!["omtc", "start", ""],
        vec!["omtc", "", "start"],
        // The identity option is accepted at most once.
        vec!["omtc", "start", "--identity", "/one", "--identity", "/two"],
        // The role words must come first; options do not lead.
        vec!["omtc", "--identity", "/example/id", "start"],
        vec!["omtc", "terminal", "--identity", "/example/id", "daemon"],
        vec!["omtc", "start", "--identity", "/example/id", "bogus"],
        vec!["omtc", "start", "--keep-holder"],
    ] {
        assert!(!exact(&line), "{line:?}");
    }
    use crate::runtime::transport_command_line_is_exact as recorded;
    assert!(recorded(b"omtc\0start\0"));
    assert!(recorded(b"/home/u/.omt/omtc\0takeover\0--keep-holder\0"));
    assert!(
        recorded(b"omtc\0start\0--identity\0/example/id\0"),
        "a live start carrying the supported identity option is a transport"
    );
    assert!(!recorded(b"omtc\0start\0\0"), "an empty argument after the role");
    assert!(!recorded(b"omtc\0start"), "no final NUL: not the kernel's record of a plain exec");
    assert!(!recorded(b"omtc\0terminal\0daemon\0extra\0"));
    assert!(!recorded(b"omtc\0start\0--identity\0/a\0--identity\0/b\0"));
    assert!(!recorded(b""));
}
