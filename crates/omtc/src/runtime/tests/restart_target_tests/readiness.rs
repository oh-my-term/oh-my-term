use super::*;

#[test]
fn only_a_process_that_reached_foreground_ready_is_reported_as_a_transport() {
    let world = Installation::new();
    world.with(|| {
        let ready_path = crate::runtime::transport_ready_file_path();
        let instance_of = |pid: u32| {
            omtc_lib::uds_client::process_instance(pid)
                .expect("a Linux stand-in has a process instance")
        };
        let boot_id = crate::runtime::current_boot_id().expect("the boot id is readable");
        let ready_text = |pid: u32, instance: u64, boot: &str| {
            format!("{header} 1 {pid} {instance} {boot}\n", header = "omt-transport-ready")
        };

        // 1. SLOT CLAIMED: `try_claim_transport_slot` writes the
        //    claimant's own pid, but the process has not reached the
        //    foreground role. `terminal.pid` naming it is not enough.
        let claimer = world.start_command_line(&["start"], &world.home());
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", claimer.pid())).unwrap();
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", claimer.pid()),
        )
        .unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("a slot claim is not a foreground transport");
        assert!(
            refused.contains("readiness record"),
            "the reason names the missing readiness evidence: {refused}"
        );
        assert!(claimer.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        let _ = std::fs::remove_file(&ready_path);
        drop(claimer);

        // 2. DELEGATED RE-REGISTRATION: another `start` writes a live
        //    survivor's pid into a lost record. That write is the
        //    production `reregister_lost_pid_file`, and it still does
        //    not make the survivor ready.
        let survivor = world.start(crate::runtime::Role::Transport, &[], &world.home());
        assert_eq!(
            crate::runtime::reregister_lost_pid_file_with_grace(
                survivor.pid(),
                std::time::Duration::ZERO
            ),
            crate::runtime::ReregisterOutcome::Registered,
            "the lost record is re-registered for the survivor"
        );
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", survivor.pid()),
        )
        .unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("another start's registration is not a foreground transport");
        assert!(
            refused.contains("readiness record"),
            "the reason names the missing readiness evidence: {refused}"
        );
        assert!(survivor.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        drop(survivor);

        // 3. SUPERVISOR WAITING: a takeover supervisor matches the
        //    transport's spelling, but the record names the transport
        //    it waits for (or nobody), not the supervisor.
        let old = world.start_command_line(&["start"], &world.home());
        let supervisor =
            world.start_command_line(&["takeover", "--keep-holder"], &world.home());
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", old.pid())).unwrap();
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", supervisor.pid()),
        )
        .unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("a supervisor is not the transport it waits for");
        assert!(
            refused.contains(&format!(
                "names pid {}, not pid {}",
                old.pid(),
                supervisor.pid()
            )),
            "the reason names the process the transport record does: {refused}"
        );
        assert!(supervisor.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        drop(supervisor);
        drop(old);

        // 4. WORKER READY: it publishes the readiness record itself
        //    (the same writer the foreground transport calls), naming
        //    its pid and its own instance.
        let worker = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let instance = instance_of(worker.pid());
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", worker.pid())).unwrap();
        crate::runtime::write_transport_ready_record(worker.pid())
            .expect("the foreground record is published");
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", worker.pid()),
        )
        .unwrap();
        let found = crate::runtime::worker_recorded_transport()
            .expect("the worker is judgeable")
            .expect("a worker that published its readiness record is reported");
        assert_eq!(found.pid, worker.pid());
        assert!(worker.alive(), "the report signals nothing");

        // The record's TIME is auxiliary: a back-dated or future mtime
        // neither vouches for it nor takes the evidence away; only the
        // instance in its CONTENT ties it to the process (r23 review,
        // finding 2).
        for offset in [-60i64, 60] {
            let when = if offset < 0 {
                std::time::SystemTime::now()
                    - std::time::Duration::from_secs(offset.unsigned_abs())
            } else {
                std::time::SystemTime::now()
                    + std::time::Duration::from_secs(offset.unsigned_abs())
            };
            for path in [crate::runtime::pid_file_path(), ready_path.clone()] {
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(when).unwrap();
            }
            let found = crate::runtime::worker_recorded_transport()
                .expect("the record is still judgeable")
                .expect("an mtime is not the evidence");
            assert_eq!(found.pid, worker.pid());
        }

        // A record naming another INSTANCE is a reused number, even
        // when its mtime is just now.
        std::fs::write(
            &ready_path,
            ready_text(worker.pid(), instance.wrapping_add(1), &boot_id),
        )
        .unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("another instance is a reused number");
        assert!(
            refused.contains("different process instance"),
            "the reason names the instance: {refused}"
        );

        // A record naming another PID cannot vouch for this one.
        std::fs::write(
            &ready_path,
            ready_text(worker.pid().wrapping_add(1), instance, &boot_id),
        )
        .unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("another pid in the readiness record is not this process");
        assert!(
            refused.contains(&format!(
                "names pid {}, not pid {}",
                worker.pid().wrapping_add(1),
                worker.pid()
            )),
            "the reason names the pid: {refused}"
        );

        // A record from ANOTHER BOOT cannot vouch for this process,
        // even when the pid and the start ticks happen to agree.
        std::fs::write(
            &ready_path,
            ready_text(worker.pid(), instance, "00000000-0000-0000-0000-000000000000"),
        )
        .unwrap();
        let refused =
            crate::runtime::worker_recorded_transport().expect_err("another boot is not this process");
        assert!(
            refused.contains("another boot"),
            "the reason names the boot: {refused}"
        );

        // An old or foreign format is not recognised, and a missing
        // record is no evidence.
        std::fs::write(&ready_path, format!("{}\n", worker.pid())).unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("an unrecognised record is no evidence");
        assert!(
            refused.contains("does not recognise"),
            "the reason names the format: {refused}"
        );
        std::fs::remove_file(&ready_path).unwrap();
        let refused = crate::runtime::worker_recorded_transport()
            .expect_err("a missing readiness record is no evidence");
        assert!(
            refused.contains("readiness record"),
            "the reason names the missing evidence: {refused}"
        );

        assert!(worker.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        drop(worker);
    });
}

#[test]
fn the_readiness_record_must_name_the_instance_the_entry_snapshot_pinned() {
    let world = Installation::new();
    world.with(|| {
        let worker = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let pid = worker.pid();
        let entry = omtc_lib::uds_client::process_instance(pid)
            .expect("a Linux stand-in has a process instance")
            .wrapping_add(1_000);
        let boot = crate::runtime::current_boot_id().expect("the boot id is readable");
        let ready_text =
            |instance: u64| format!("omt-transport-ready 1 {pid} {instance} {boot}\n");
        std::fs::write(crate::runtime::pid_file_path(), format!("{pid}")).unwrap();
        std::fs::write(omt_common::paths::worker_pid_path(), format!("{pid}\n")).unwrap();

        // All three ticks agree: the entry snapshot, the record and the
        // pid after the records name one instance, so the report names
        // THAT instance.
        std::fs::write(crate::runtime::transport_ready_file_path(), ready_text(entry)).unwrap();
        let steady = |_: u32| Some(entry);
        assert_eq!(
            crate::runtime::worker_recorded_transport_observed(&steady)
                .expect("one instance is judgeable")
                .expect("three agreeing ticks name the process"),
            crate::runtime::ProcessSnapshot {
                pid,
                instance: Some(entry)
            }
        );

        // The record names another instance than the entry did: a
        // reused number, not this entry's readiness.
        std::fs::write(crate::runtime::transport_ready_file_path(), ready_text(entry + 1)).unwrap();
        let refused = crate::runtime::worker_recorded_transport_observed(&steady)
            .expect_err("the record must belong to the entry snapshot's instance");
        assert!(
            refused.contains("different process instance"),
            "the reason names the instance mismatch: {refused}"
        );

        // The record agrees with the entry, but the pid names another
        // instance after the records were read: the next process took
        // the number, and its evidence must not be reported as the
        // entry's.
        std::fs::write(crate::runtime::transport_ready_file_path(), ready_text(entry)).unwrap();
        let ticks = std::cell::Cell::new(0);
        let changing_hands = |_: u32| {
            let read = ticks.get();
            ticks.set(read + 1);
            Some(if read < 2 { entry } else { entry + 1 })
        };
        let refused = crate::runtime::worker_recorded_transport_observed(&changing_hands).expect_err(
            "the pid must still be the entry instance after its records were read",
        );
        assert!(
            refused.contains("changed while"),
            "the reason names the change after the records: {refused}"
        );
        assert!(worker.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
        std::fs::remove_file(crate::runtime::transport_ready_file_path()).unwrap();
    });
}

#[test]
fn a_process_at_the_transport_entry_without_ownership_is_not_called_an_identified_transport()
{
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
            let pid = transport.pid();
            std::fs::write(omt_common::paths::worker_pid_path(), format!("{pid}\n")).unwrap();
            // Both sides see no record directory at that name, so the
            // transport's own directory cannot be told apart from
            // another installation's: ownership is Unknown while the
            // candidate is alive and its ENTRY is a transport.
            let moved = world.home().join(".omt-moved");
            std::fs::rename(world.home().join(".omt"), &moved).unwrap();
            let reason = crate::daemon_ctl::report_a_transport_left_running()
                .expect_err("unknown ownership is unfinished business");
            assert!(
                reason.contains("entered the transport entry"),
                "the reason names the entry, not a confirmed role: {reason}"
            );
            assert!(
                reason.contains("whether it belongs to this installation"),
                "the reason names ownership as unconfirmed: {reason}"
            );
            assert!(
                !reason.contains("an identified transport"),
                "a process whose readiness was never read is not an identified transport: \
                 {reason}"
            );
            assert!(
                !crate::runtime::RECORD_READ_PIDS.lock().unwrap().contains(&pid),
                "the report opened a record even though ownership was unknown"
            );
            assert_eq!(
                crate::runtime::process_liveness(pid),
                crate::runtime::ProcessLiveness::Alive,
                "the report signals nothing"
            );
            std::fs::rename(&moved, world.home().join(".omt")).unwrap();
            std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        })
    });
}

#[test]
fn a_program_replaced_while_its_arguments_are_read_is_not_a_transport() {
    use crate::runtime::{ExeEvidence, FileId, ImageName, InstallationBinary, SlotFile};
    let first = ExeEvidence {
        file: FileId {
            device: 1,
            inode: 2,
        },
        name: ImageName::At("/first/omtc".into()),
    };
    let second = ExeEvidence {
        file: FileId {
            device: 1,
            inode: 3,
        },
        name: ImageName::At("/second/omtc".into()),
    };
    let installation = [InstallationBinary {
        path: None,
        file: SlotFile::There(first.file),
    }];
    for (before, after) in [
        (Some(first.clone()), Some(second.clone())),
        (None, Some(second.clone())),
        (Some(first.clone()), None),
    ] {
        let reading = crate::runtime::transport_report_reading_observed(
            7,
            before,
            Ok(b"omtc\0start\0--resumed\0".to_vec()),
            after,
            &installation,
        );
        assert!(
            matches!(
                reading,
                crate::runtime::RoleReading::Unknown(ref why) if why.contains("replaced")
            ),
            "an image that changed mid-observation is Unknown: {reading:?}"
        );
    }
}

#[test]
fn a_management_command_seen_across_an_image_change_is_unknown() {
    use crate::runtime::{ExeEvidence, FileId, ImageName, InstallationBinary, SlotFile};
    let first = ExeEvidence {
        file: FileId {
            device: 1,
            inode: 2,
        },
        name: ImageName::At("/first/omtc".into()),
    };
    let second = ExeEvidence {
        file: FileId {
            device: 1,
            inode: 3,
        },
        name: ImageName::At("/second/omtc".into()),
    };
    // The SECOND image is this installation's binary and the readiness
    // record would pass — the answer must still be Unknown by type,
    // not merely be worded differently.
    let installation = [InstallationBinary {
        path: None,
        file: SlotFile::There(second.file),
    }];
    for (before, after) in [
        (Some(first.clone()), Some(second.clone())),
        (Some(second.clone()), Some(first.clone())),
    ] {
        let reading = crate::runtime::transport_report_reading_observed(
            7,
            before,
            Ok(b"omtc\0terminal\0daemon\0list\0".to_vec()),
            after,
            &installation,
        );
        assert!(
            matches!(
                reading,
                crate::runtime::RoleReading::Unknown(ref why) if why.contains("replaced")
            ),
            "a management line across an image change is Unknown: {reading:?}"
        );
    }
    // A stable management command is still positively not a transport.
    assert_eq!(
        crate::runtime::transport_report_reading_observed(
            7,
            Some(first.clone()),
            Ok(b"omtc\0terminal\0daemon\0list\0".to_vec()),
            Some(first),
            &installation,
        ),
        crate::runtime::RoleReading::NotRole
    );
}

#[test]
fn a_readiness_record_is_one_versioned_record() {
    let parsed = crate::runtime::parse_transport_ready_record(
        "omt-transport-ready 1 4242 9001 01234567-89ab-cdef-0123-456789abcdef\n",
    )
    .expect("the published form is recognised");
    assert_eq!(parsed.pid, 4242);
    assert_eq!(parsed.instance, 9001);
    assert_eq!(parsed.boot_id, "01234567-89ab-cdef-0123-456789abcdef");
    for text in [
        "",
        "4242",
        "omt-transport-ready",
        "omt-transport-ready 2 4242 9001 0123",
        "omt-transport-ready 1 4242 9001",
        "omt-transport-ready 1 4242 9001 0123 extra",
        "something-else 1 4242 9001 0123",
    ] {
        assert!(
            crate::runtime::parse_transport_ready_record(text).is_none(),
            "{text:?} is not recognised"
        );
    }
}

#[test]
fn a_record_is_read_through_the_candidate_root_not_this_process_view() {
    let root = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(root.path().join("records")).unwrap();
    std::fs::write(
        root.path().join("records").join(crate::runtime::TRANSPORT_READY_FILE),
        b"under the candidate root\n",
    )
    .unwrap();
    // The record directory is named by an absolute symlink; under
    // RESOLVE_IN_ROOT the target is resolved INSIDE the root.
    std::os::unix::fs::symlink("/records", root.path().join("omt")).unwrap();
    let root_handle = crate::runtime::open_directory_handle(root.path()).unwrap();
    let bytes = crate::runtime::read_regular_file_in_root_handle(
        &root_handle,
        std::path::Path::new("/omt/terminal.ready"),
        crate::runtime::TRANSPORT_READY_LIMIT,
    )
    .expect("the record resolves under the candidate root");
    assert_eq!(bytes, b"under the candidate root\n");

    // The final component is not followed: a linked record is refused.
    std::os::unix::fs::symlink(
        "records/terminal.ready",
        root.path().join("linked.ready"),
    )
    .unwrap();
    assert!(
        crate::runtime::read_regular_file_in_root_handle(
            &root_handle,
            std::path::Path::new("/linked.ready"),
            crate::runtime::TRANSPORT_READY_LIMIT,
        )
        .is_err(),
        "a record that is a link is not read"
    );

    // A directory is not a record, and an oversized file is not read
    // whole (a pipe or a device could otherwise block the report).
    assert!(
        crate::runtime::read_regular_file_in_root_handle(
            &root_handle,
            std::path::Path::new("/records"),
            crate::runtime::TRANSPORT_READY_LIMIT,
        )
        .is_err(),
        "a directory is not a record"
    );
    std::fs::write(root.path().join("big"), vec![b'x'; 513]).unwrap();
    let refused = crate::runtime::read_regular_file_in_root_handle(
        &root_handle,
        std::path::Path::new("/big"),
        crate::runtime::TRANSPORT_READY_LIMIT,
    )
    .expect_err("an oversized file is not a record");
    assert!(refused.contains("larger than a record"), "{refused}");
}

#[test]
fn a_fifo_readiness_record_is_unknown_without_waiting() {
    let world = Installation::new();
    world.with(|| {
        let worker = world.start(crate::runtime::Role::Transport, &[], &world.home());
        let pid = worker.pid();
        std::fs::write(crate::runtime::pid_file_path(), format!("{pid}")).unwrap();
        make_fifo(&crate::runtime::transport_ready_file_path());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{pid}\n"),
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(format!("{:?}", crate::runtime::worker_recorded_transport()));
        });
        let reported = match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(reported) => reported,
            Err(_) => panic!(
                "the report waited on a FIFO readiness record instead of refusing it"
            ),
        };
        assert!(
            reported.starts_with("Err("),
            "a special record makes the answer UNKNOWN, not absent: {reported}"
        );
        assert!(
            reported.contains("is not a regular file"),
            "the reason names the special file: {reported}"
        );
        assert!(worker.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
        std::fs::remove_file(crate::runtime::pid_file_path()).unwrap();
    });
}

/// issue #16, r23 review (finding 3): ownership is checked BEFORE the
/// readiness record is opened. A candidate that keeps its records in
/// another profile is not named even when a forged readiness record
/// naming it sits in THIS profile's directory.
#[test]
fn another_profiles_candidate_is_not_named_from_this_profiles_record() {
    let world = Installation::new();
    world.with(|| {
        let other_home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(other_home.path().join(".omt")).unwrap();
        let candidate = world.start(crate::runtime::Role::Transport, &[], other_home.path());
        // Forge the strongest evidence there is, in OUR directory.
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", candidate.pid())).unwrap();
        crate::runtime::write_transport_ready_record(candidate.pid())
            .expect("the forged record is published in this profile");
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", candidate.pid()),
        )
        .unwrap();
        assert_eq!(
            crate::runtime::worker_recorded_transport().unwrap(),
            None,
            "another profile's candidate is not this stop's unfinished business"
        );
        assert!(candidate.alive(), "the report signals nothing");
    });
}

#[test]
fn a_worker_record_of_another_profiles_transport_is_not_reported_by_stop() {
    use std::os::unix::ffi::OsStrExt;
    let world = Installation::new();
    world.with(|| {
        let other_home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(other_home.path().join(".omt")).unwrap();
        // The scope BOTH installations are told to use.
        let omt_dir = world.home().join(".omt");
        let slot = omt_common::paths::omtc_run_path();

        let mut command = std::process::Command::new(&slot);
        command
            .arg("start")
            .args(["--resumed", "--resumed"])
            .current_dir(world.scripts.path())
            .env("HOME", other_home.path())
            .env("OMT_DIR", &omt_dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let child = crate::runtime::ChildGuard::new(command.spawn().unwrap());
        let pid = child.id();
        let expected: Vec<Vec<u8>> = std::iter::once(slot.as_os_str().as_bytes().to_vec())
            .chain([
                b"start".to_vec(),
                b"--resumed".to_vec(),
                b"--resumed".to_vec(),
            ])
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while argv_of(pid).as_deref() != Some(expected.as_slice()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the other profile's stand-in never took its command line"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            crate::runtime::instance_scope_of(pid).as_deref(),
            crate::runtime::own_instance_scope().as_deref(),
            "the shared OMT_DIR makes the coarse scope equal"
        );
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{pid}\n"),
        )
        .unwrap();
        assert_eq!(
            crate::runtime::worker_recorded_transport()
                .expect("a judgeable transport owns a clean answer"),
            None,
            "another profile's transport is not this installation's leftover"
        );
        assert_eq!(
            crate::runtime::process_liveness(pid),
            crate::runtime::ProcessLiveness::Alive,
            "the report signals nothing"
        );
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
    });
}

#[test]
fn an_excluded_scope_is_not_entered_to_read_its_record() {
    let world = Installation::new();
    world.with(|| {
        let launcher_dir = tempfile::TempDir::new().unwrap();
        let candidate = world.start_with_omt_dir(
            crate::runtime::Role::Transport,
            &[],
            &world.home(),
            launcher_dir.path(),
        );
        // Same HOME, different `OMT_DIR`: the transport's record
        // directory is this installation's, its scope is not.
        assert_eq!(
            crate::runtime::record_directory_is_ours(candidate.pid(), crate::runtime::Role::Transport),
            Ok(()),
            "the shared HOME puts both transports' records in one directory"
        );
        assert_ne!(
            crate::runtime::instance_scope_of(candidate.pid()),
            crate::runtime::own_instance_scope(),
            "the different OMT_DIR excludes the candidate by scope"
        );
        make_fifo(&crate::runtime::pid_file_path());
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", candidate.pid()),
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(format!("{:?}", crate::runtime::worker_recorded_transport()));
        });
        let reported = match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(reported) => reported,
            Err(_) => panic!(
                "the report opened an excluded candidate's FIFO record instead of \
                 skipping it by scope"
            ),
        };
        assert_eq!(
            reported, "Ok(None)",
            "an excluded scope is another installation's business, not this stop's"
        );
        assert!(
            !crate::runtime::RECORD_READ_PIDS
                .lock()
                .unwrap()
                .contains(&candidate.pid()),
            "the excluded candidate's record was opened before its scope was checked"
        );
        assert!(candidate.alive(), "the report signals nothing");
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();
    });
}

#[test]
fn a_cleanup_keeps_a_successors_readiness_record() {
    let world = Installation::new();
    world.with(|| {
        let successor = world.start(crate::runtime::Role::Transport, &[], &world.home());
        // The old transport's registration (this process stands in for
        // it) beside the readiness record the successor published.
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", std::process::id())).unwrap();
        crate::runtime::write_transport_ready_record(successor.pid())
            .expect("the successor's readiness record is published");
        crate::runtime::remove_pid_file();
        assert!(
            !crate::runtime::pid_file_path().exists(),
            "the old registration was removed"
        );
        let ready = std::fs::read_to_string(crate::runtime::transport_ready_file_path())
            .expect("the successor's readiness record survived the cleanup");
        let record = crate::runtime::parse_transport_ready_record(&ready)
            .expect("the surviving record is still one readiness record");
        assert_eq!(
            record.pid,
            successor.pid(),
            "the surviving record still names the successor"
        );

        // The successor's pid publication is the other half of the
        // window; the report must still confirm it from the surviving
        // record.
        std::fs::write(crate::runtime::pid_file_path(), format!("{}", successor.pid())).unwrap();
        std::fs::write(
            omt_common::paths::worker_pid_path(),
            format!("{}\n", successor.pid()),
        )
        .unwrap();
        let found = crate::runtime::worker_recorded_transport()
            .expect("the successor is judgeable")
            .expect("the successor's surviving evidence confirms it");
        assert_eq!(found.pid, successor.pid());
        std::fs::remove_file(omt_common::paths::worker_pid_path()).unwrap();

        // The forced clear (a control command's path) keeps the record
        // too.
        crate::runtime::write_transport_ready_record(successor.pid()).unwrap();
        crate::runtime::remove_pid_file_forced();
        assert!(
            !crate::runtime::pid_file_path().exists(),
            "the forced clear removed the registration"
        );
        assert!(
            crate::runtime::transport_ready_file_path().exists(),
            "the forced clear kept the readiness record"
        );
        drop(successor);
    });
}

#[test]
fn a_published_readiness_record_does_not_reuse_a_guessable_temporary_name() {
    let world = Installation::new();
    world.with(|| {
        let directory = crate::runtime::transport_ready_file_path()
            .parent()
            .expect("the record has a directory")
            .to_path_buf();
        let fixed = directory.join(format!(
            ".{}.{}.tmp",
            crate::runtime::TRANSPORT_READY_FILE,
            std::process::id()
        ));
        let pid = std::process::id();

        // A plain file at the old fixed name is neither truncated nor
        // renamed away.
        std::fs::write(&fixed, b"not mine\n").unwrap();
        crate::runtime::write_transport_ready_record(pid).expect("the record is published");
        assert_eq!(
            std::fs::read(&fixed).unwrap_or_default(),
            b"not mine\n",
            "a pre-existing file at the old temporary name was left alone"
        );
        std::fs::remove_file(&fixed).unwrap();

        // A symlink at that name is not written through and is not
        // replaced by the publisher's rename.
        let target = directory.join("target-of-the-link");
        std::fs::write(&target, b"target stays\n").unwrap();
        std::os::unix::fs::symlink(&target, &fixed).unwrap();
        crate::runtime::write_transport_ready_record(pid).expect("the record is published");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"target stays\n",
            "the publisher did not write through the link"
        );
        assert!(
            fixed.symlink_metadata().unwrap().file_type().is_symlink(),
            "the publisher did not replace the link"
        );
        std::fs::remove_file(&fixed).unwrap();
        std::fs::remove_file(&target).unwrap();

        // A FIFO at that name must not make publication wait.
        make_fifo(&fixed);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::runtime::write_transport_ready_record(std::process::id()));
        });
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => panic!("publishing the record failed: {error}"),
            Err(_) => panic!("publishing waited on a FIFO at the temporary name"),
        }
        let ready = std::fs::read_to_string(crate::runtime::transport_ready_file_path()).unwrap();
        assert!(
            crate::runtime::parse_transport_ready_record(&ready).is_some(),
            "the published record is one readiness record: {ready:?}"
        );
        std::fs::remove_file(&fixed).unwrap();
    });
}
