use super::*;

#[cfg(unix)]
#[test]
fn a_restart_does_not_clear_a_transport_record_that_became_a_transport() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let record = temp.path().join(".omt/terminal.pid");
    let mut child = super::transport_heal_tests::transport_shaped_child();
    temp_env::with_var("HOME", Some(temp.path()), || {
        // No record: nothing to clear.
        assert_eq!(clear_transport_record_after_restart(None), Ok(()));

        // A record naming a live transport: another start got there
        // first. The record stays (the old code removed it by path and
        // then started a second transport next to it).
        std::fs::write(&record, format!("{}\n", child.id())).unwrap();
        let outcome = clear_transport_record_after_restart(None);
        assert!(
            matches!(&outcome, Err(why) if why.contains("another start got there first")),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            child.id().to_string(),
            "the successor's record was left where it was"
        );

        // A record that cannot be read stops the restart too: nothing
        // was claimed or removed.
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        let outcome = clear_transport_record_after_restart(None);
        assert!(
            matches!(&outcome, Err(why) if why.contains("cannot be read")),
            "{outcome:?}"
        );
        assert!(record.is_dir(), "the unreadable record was left alone");

        // A record that is there but does not parse may be a concurrent
        // writer's half-written file; it is not unlinked by path
        //.
        std::fs::remove_dir(&record).unwrap();
        std::fs::write(&record, "not a pid\n").unwrap();
        let outcome = clear_transport_record_after_restart(None);
        assert!(
            matches!(&outcome, Err(why) if why.contains("does not name a process")),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "not a pid\n",
            "the unparseable record is left where it was"
        );

        // A record naming a dead pid is a residue, and goes — through
        // the claim, so what is at the path when the removal runs is
        // read again rather than unlinked blind.
        std::fs::write(&record, "4000000\n").unwrap();
        assert_eq!(clear_transport_record_after_restart(None), Ok(()));
        assert!(!record.exists(), "a stale record is cleared");
    });
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
#[test]
fn a_restart_keeps_the_endpoint_and_record_of_a_holder_that_answers() {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let record = temp.path().join(".omt/pty-holder.pid");
    let socket = temp.path().join(".omt/pty.sock");
    temp_env::with_var("HOME", Some(temp.path()), || {
        std::fs::write(&record, "4000000\n").unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = thread::spawn(move || {
            // Answer one probe; give up after a few seconds so that a
            // reverse run (which may not probe at all) cannot hang the
            // join.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let mut reader =
                            std::io::BufReader::new(stream.try_clone().unwrap());
                        let mut writer = stream;
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        let message: holder::HolderMessage =
                            serde_json::from_str(&line).unwrap();
                        assert_eq!(message.msg_type, "list");
                        let reply = serde_json::to_string(&holder::HolderMessage {
                            msg_type: "list_result".into(),
                            sessions: Vec::new(),
                            recently_exited: Vec::new(),
                            ..Default::default()
                        })
                        .unwrap()
                            + "\n";
                        writer.write_all(reply.as_bytes()).unwrap();
                        return;
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        // An answering endpoint is a holder behind it, recorded or not:
        // the restart stops and keeps both (issue #16, codex round 13,
        // finding 5 — it used to return Ok and let the outer sweep and
        // start run).
        let seat = SeatLock::try_take().expect("the seat is free");
        let refused = clear_stale_holder_records_after_restart(&seat)
            .expect_err("an answering holder stops the cleanup");
        assert!(refused.contains("another start got there first"), "{refused}");
        handle.join().unwrap();
        assert!(record.exists(), "an answering holder's record was left alone");
        assert!(socket.exists(), "an answering holder's endpoint was left alone");

        // With the listener gone, the stale record goes. The endpoint
        // is the CALLER's to remove under the seat (daemon_ctl), so it
        // is untouched here.
        assert_eq!(clear_stale_holder_records_after_restart(&seat), Ok(()));
        assert!(!record.exists(), "a stale holder record is cleared");
        assert!(socket.exists(), "the helper no longer unlinks the endpoint itself");
        drop(seat);
    });
}

/// issue #16, r14 review (finding 4): the second holder look is judged
/// against the FIRST. Only the very process the restart set out to end
/// may be signalled; one that appeared meanwhile, or that replaced the
/// first, is a successor and the restart must stop.
#[test]
fn a_holder_that_appears_or_replaces_the_first_is_not_the_restarts_to_end() {
    use super::HolderAfterWait;
    let first = super::ProcessSnapshot { pid: 10, instance: Some(1) };
    let same = super::ProcessSnapshot { pid: 10, instance: Some(1) };
    let recycled = super::ProcessSnapshot { pid: 10, instance: Some(2) };
    let other = super::ProcessSnapshot { pid: 11, instance: Some(1) };
    assert_eq!(
        super::holder_after_wait(Some(first), super::SnapshotLook::Running(same)),
        HolderAfterWait::Same(same)
    );
    assert_eq!(
        super::holder_after_wait(Some(first), super::SnapshotLook::Running(recycled)),
        HolderAfterWait::Replaced(10),
        "the number after the first process ended is not the first"
    );
    assert_eq!(
        super::holder_after_wait(Some(first), super::SnapshotLook::Running(other)),
        HolderAfterWait::Replaced(11)
    );
    assert_eq!(
        super::holder_after_wait(None, super::SnapshotLook::Running(other)),
        HolderAfterWait::Appeared(11),
        "none at the first look, one now: not the restart's holder"
    );
    assert_eq!(
        super::holder_after_wait(Some(first), super::SnapshotLook::Absent),
        HolderAfterWait::Absent
    );
    assert_eq!(
        super::holder_after_wait(None, super::SnapshotLook::Absent),
        HolderAfterWait::Absent
    );
    assert_eq!(
        super::holder_after_wait(Some(first), super::SnapshotLook::Unknown("no cmdline".into())),
        HolderAfterWait::Unknown("no cmdline".into())
    );
    // On a platform that reads instances, a snapshot without one is
    // never "the same process".
    if super::process_instances_are_known() {
        let unknown_instance = super::ProcessSnapshot { pid: 10, instance: None };
        assert_eq!(
            super::holder_after_wait(
                Some(unknown_instance),
                super::SnapshotLook::Running(unknown_instance)
            ),
            HolderAfterWait::Replaced(10)
        );
    }
}

#[cfg(unix)]
#[test]
fn a_live_process_named_by_the_holder_record_is_not_cleared() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let record = temp.path().join(".omt/pty-holder.pid");
    temp_env::with_var("HOME", Some(temp.path()), || {
        std::fs::write(&record, format!("{}\n", std::process::id())).unwrap();
        let seat = SeatLock::try_take().expect("the seat is free");
        let refused = clear_stale_holder_records_after_restart(&seat)
            .expect_err("a live process the holder record names is not cleared over");
        assert!(refused.contains("ownership cannot be confirmed"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap().trim(),
            std::process::id().to_string(),
            "the record is still exactly where it was"
        );
        assert!(record.exists());
        drop(seat);
    });
}

#[cfg(unix)]
#[test]
fn a_holder_record_that_changed_hands_after_the_judgment_is_left_alone() {
    use super::HolderRecord;
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let record = temp.path().join(".omt/pty-holder.pid");
    temp_env::with_var("HOME", Some(temp.path()), || {
        std::fs::write(&record, "5000\n").unwrap();
        let refused = clear_holder_record_after_absence(HolderRecord::Gone(Some(4242)))
            .expect_err("a record naming another process is not the one judged");
        assert!(refused.contains("changed hands"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "5000\n",
            "what is there now was left alone"
        );

        // The judged record is gone: nothing to remove, a clean outcome.
        std::fs::remove_file(&record).unwrap();
        assert_eq!(
            clear_holder_record_after_absence(HolderRecord::Gone(Some(4242))),
            Ok(())
        );
    });
}

#[cfg(unix)]
#[test]
fn a_restart_stops_at_a_holder_record_it_cannot_read() {
    let _guard = TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let record = temp.path().join(".omt/pty-holder.pid");
    temp_env::with_var("HOME", Some(temp.path()), || {
        std::fs::create_dir(&record).unwrap();
        let seat = SeatLock::try_take().expect("the seat is free");
        let outcome = clear_stale_holder_records_after_restart(&seat);
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(record.is_dir(), "the unreadable record was left alone");
        drop(seat);
    });
}
