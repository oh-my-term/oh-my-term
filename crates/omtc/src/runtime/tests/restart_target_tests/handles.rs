/// The LIBERAL spelling: what
/// the dispatcher really runs — `cmd_start`/`cmd_terminal_takeover`
/// ignore trailing arguments and match their one flag anywhere, and the
/// pre-3.43 spellings handed their whole tail on. A live process of
/// these shapes is a transport whose record must not be reclaimed,
/// even where a signal is not authorized.
#[test]
fn a_transport_may_still_be_running_under_flags_the_signal_does_not_accept() {
    use crate::runtime::transport_may_be_running_args as may;
    use crate::runtime::transport_args_are_exact as exact;
    for line in [
        vec!["omtc", "start"],
        vec!["omtc", "start", "--resumed"],
        vec!["omtc", "start", "--resumed", "--resumed"],
        vec!["omtc", "start", "bogus"],
        vec!["omtc", "start", "--identity", "/one", "--identity", "/two"],
        vec!["omtc", "takeover", "--keep-holder", "--keep-holder"],
        vec!["omtc", "takeover", "whatever"],
        vec!["omtc", "terminal", "daemon"],
        vec!["omtc", "terminal", "daemon", "--identity", "/example/id"],
        vec!["omtc", "terminal", "takeover", "--anything"],
    ] {
        assert!(may(&line), "{line:?} may be running");
    }
    for line in [
        vec!["omtc", "startx"],
        vec!["omtc", "terminal"],
        vec!["omtc", "terminal", "start"],
        vec!["", "start"],
        vec!["omtc"],
    ] {
        assert!(!may(&line), "{line:?} is no transport");
    }
    // The two predicates are deliberately different: the reclaim path
    // keeps the record of a shape the signal path refuses.
    assert!(may(&["omtc", "start", "--resumed", "--resumed"]));
    assert!(!exact(&["omtc", "start", "--resumed", "--resumed"]));
}

#[cfg(target_os = "linux")]
#[test]
fn the_stop_report_keeps_transport_management_and_unreadable_arguments_apart() {
    use crate::runtime::transport_report_reading_of as reading;
    use crate::runtime::RoleReading::{IsRole, NotRole, Unknown};
    // Really-running transport shapes, the liberal ones included.
    for line in [
        "omtc\0start\0",
        "omtc\0start\0--resumed\0--resumed\0",
        "omtc\0takeover\0--keep-holder\0",
        "omtc\0terminal\0daemon\0",
        "omtc\0terminal\0takeover\0--anything\0",
    ] {
        assert_eq!(reading(7, line.as_bytes()), IsRole, "{line:?}");
    }
    // `main` dispatches on `args[1]`; it never requires a non-empty
    // program name.
    assert_eq!(
        reading(7, b"\0start\0--resumed\0"),
        IsRole,
        "an empty argv[0] still dispatches `start`"
    );
    // The dispatcher maps these to `status`/`stop`/`restart`, or to
    // usage and exit 1 — none of them runs a transport.
    for line in [
        "omtc\0terminal\0daemon\0list\0",
        "omtc\0terminal\0daemon\0kill\0",
        "omtc\0terminal\0daemon\0restart\0",
        "omtc\0terminal\0daemon\0--identity\0/x\0",
        "omtc\0status\0",
        "omtc\0pty-holder\0",
    ] {
        assert_eq!(reading(7, line.as_bytes()), NotRole, "{line:?}");
    }
    // A read that did not produce the kernel's complete argv record
    // says nothing.
    assert!(matches!(reading(7, b"omtc\0start"), Unknown(_)), "no final NUL");
    assert!(matches!(reading(7, b""), Unknown(_)), "an empty record");
    // `main` collects `std::env::args()`, which cannot carry a
    // non-Unicode argument: such a line never dispatched, so it is not
    // judged as a transport on the lossy replacement (issue #16, r21
    // review, finding 3).
    assert!(
        matches!(reading(7, b"omtc\0start\0\xff\0"), Unknown(_)),
        "non-UTF-8 arguments are not decodable"
    );
}

#[test]
fn a_windows_command_line_is_split_as_the_program_receives_it() {
    use crate::runtime::split_command_line as split;
    assert_eq!(
        split(r#""C:\Users\a b\.omt\omtc.exe" pty-holder"#),
        [r"C:\Users\a b\.omt\omtc.exe", "pty-holder"]
    );
    assert_eq!(
        split(r"C:\omtc\omtc.exe start --resumed"),
        [r"C:\omtc\omtc.exe", "start", "--resumed"]
    );
    assert_eq!(split("omtc.exe   pty-holder  "), ["omtc.exe", "pty-holder"]);
    assert_eq!(
        split(r#""C:\p\"q\"\omtc.exe" pty-holder"#),
        [r#"C:\p"q"\omtc.exe"#, "pty-holder"]
    );
    assert_eq!(split(r#"omtc.exe "" pty-holder"#), ["omtc.exe", "", "pty-holder"]);
    assert_eq!(split(r"C:\dir\ pty-holder"), [r"C:\dir\", "pty-holder"]);
    assert_eq!(split(""), Vec::<String>::new());
    assert_eq!(split(r#""C:\omtc.exe" "pty-holder"#), [r"C:\omtc.exe", "pty-holder"]);
}

#[test]
fn a_windows_process_s_record_directory_is_read_by_its_role() {
    use crate::runtime::{Role, role_record_directory_of_environment as directory_of};
    let environment = |entries: &[(&str, &str)]| {
        entries
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect::<Vec<_>>()
    };
    let dir = |environment: &[(String, String)], role| {
        directory_of(environment, role)
            .map(|dir| crate::runtime::normalize_scope(&dir.to_string_lossy()))
    };
    let both = environment(&[("USERPROFILE", r"C:\Users\u"), ("OMT_DIR", r"D:\x")]);
    assert_eq!(
        dir(&both, Role::Transport),
        Some(r"C:\Users\u/.omt".to_string()),
        "the transport ignores OMT_DIR"
    );
    assert_eq!(
        dir(&both, Role::SlotWorker),
        Some(r"D:\x".to_string()),
        "the launcher's worker follows OMT_DIR first"
    );
    let profile_only = environment(&[("userprofile", r"C:\Users\u")]);
    assert_eq!(dir(&profile_only, Role::Holder), Some(r"C:\Users\u/.omt".to_string()));
    assert_eq!(
        dir(&environment(&[("PATH", r"C:\bin")]), Role::Transport),
        Some(".omt".to_string()),
        "no profile at all: a relative name, which anchors nothing"
    );
}

#[test]
fn a_snapshot_carries_the_instance_the_role_test_saw() {
    use crate::runtime::{
        instance_bracketed, snapshot_of_role_with, ProcessSnapshot, RoleReading,
        SnapshotLook,
    };
    use std::cell::Cell;
    assert_eq!(instance_bracketed(Some(7), Some(7)), Some(7), "the same instance on both sides");
    for (before, after) in [(Some(7), Some(9)), (None, Some(9)), (Some(7), None), (None, None)] {
        assert_eq!(
            instance_bracketed(before, after),
            None,
            "reads that do not agree ({before:?}, {after:?}) verify nothing"
        );
    }
    // The PRODUCTION sampler (the same function `look_at_role_record`
    // and `slot_worker_look` call), with the instance reader supplied:
    // the role is read between the two instance reads, and the ORDER is recorded, not just the
    // count (round 12, finding 2): moving the role read back before
    // both instance reads must fail here.
    use std::cell::RefCell;
    let order = RefCell::new(Vec::new());
    let steady = |reads: &Cell<u64>, order: &RefCell<Vec<&'static str>>| {
        let read = reads.get();
        reads.set(read + 1);
        order.borrow_mut().push("instance");
        Some(7)
    };
    let changing = |reads: &Cell<u64>, order: &RefCell<Vec<&'static str>>| {
        let read = reads.get();
        reads.set(read + 1);
        order.borrow_mut().push("instance");
        Some(7 + read)
    };
    let read_role = |verdict: RoleReading, order: &RefCell<Vec<&'static str>>| {
        order.borrow_mut().push("role");
        verdict
    };

    // IsRole: instance → role → instance, both sides equal.
    let reads = Cell::new(0);
    assert_eq!(
        snapshot_of_role_with(
            100,
            |_| read_role(RoleReading::IsRole, &order),
            |_| steady(&reads, &order)
        ),
        SnapshotLook::Running(ProcessSnapshot {
            pid: 100,
            instance: Some(7)
        })
    );
    assert_eq!(reads.get(), 2, "read on both sides of the role read");
    assert_eq!(*order.borrow(), ["instance", "role", "instance"]);
    order.borrow_mut().clear();
    assert!(
        matches!(
            snapshot_of_role_with(
                100,
                |_| read_role(RoleReading::IsRole, &order),
                |_| changing(&reads, &order)
            ),
            SnapshotLook::Unknown(_)
        ),
        "the number changed hands between the two reads: no verdict, and nothing downstream ends it"
    );
    assert_eq!(*order.borrow(), ["instance", "role", "instance"]);

    // NotRole: the SAME bracketing (round 12, finding 2). Absent only
    // when both reads agree on the process the negative verdict is
    // about; a changed or unreadable instance is Unknown.
    order.borrow_mut().clear();
    let reads = Cell::new(0);
    assert_eq!(
        snapshot_of_role_with(
            100,
            |_| read_role(RoleReading::NotRole, &order),
            |_| steady(&reads, &order)
        ),
        SnapshotLook::Absent,
        "the role does not hold of the SAME process: no snapshot"
    );
    assert_eq!(reads.get(), 2, "the negative verdict is bracketed too");
    assert_eq!(*order.borrow(), ["instance", "role", "instance"]);
    order.borrow_mut().clear();
    let reads = Cell::new(0);
    assert!(
        matches!(
            snapshot_of_role_with(
                100,
                |_| read_role(RoleReading::NotRole, &order),
                |_| changing(&reads, &order)
            ),
            SnapshotLook::Unknown(_)
        ),
        "a negative verdict about a number that changed hands proves nothing"
    );
    assert_eq!(reads.get(), 2, "and the second read was taken");
    assert_eq!(*order.borrow(), ["instance", "role", "instance"]);
    order.borrow_mut().clear();
    let reads = Cell::new(0);
    assert!(
        matches!(
            snapshot_of_role_with(
                100,
                |_| read_role(RoleReading::NotRole, &order),
                |_| {
                    reads.set(reads.get() + 1);
                    order.borrow_mut().push("instance");
                    None
                }
            ),
            SnapshotLook::Unknown(_)
        ),
        "an instance that cannot be read is no evidence of absence"
    );
    assert_eq!(reads.get(), 2);
    assert_eq!(*order.borrow(), ["instance", "role", "instance"]);

    // Unknown role: not judged of a process nobody read.
    order.borrow_mut().clear();
    let reads = Cell::new(0);
    assert_eq!(
        snapshot_of_role_with(
            100,
            |_| read_role(RoleReading::Unknown("no cmdline".into()), &order),
            |_| steady(&reads, &order)
        ),
        SnapshotLook::Unknown("no cmdline".into()),
        "an unreadable role is not absence"
    );
    assert_eq!(reads.get(), 1, "…and needs no second instance read");
    assert_eq!(*order.borrow(), ["instance", "role"]);
}

#[test]
fn a_live_holder_is_snapshotted_with_its_own_instance() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let omt = temp.path().join(".omt");
    std::fs::create_dir_all(&omt).unwrap();
    // A stand-in whose command line is exactly `omtc pty-holder`. It
    // blocks on a `read` of the stdin this test holds open — a
    // `sleep` of its own would outlive it and linger after the test.
    std::fs::write(temp.path().join("pty-holder"), "read -r __\n").unwrap();
    let mut stand_in = std::process::Command::new("bash")
        .args(["-c", "exec -a omtc bash pty-holder"])
        .current_dir(temp.path())
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("a holder-shaped stand-in");
    let pid = stand_in.id();
    let record = omt.join("pty-holder.pid");
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            // Wait until the kernel reports the stand-in's final argv.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !crate::runtime::holder_role_holds(pid) {
                assert!(std::time::Instant::now() < deadline, "the stand-in never took its role");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::fs::write(&record, format!("{pid}\n")).unwrap();
            let snapshot = crate::runtime::holder_snapshot().expect("the holder the record names is snapshotted");
            assert_eq!(snapshot.pid, pid);
            assert_eq!(
                snapshot.instance,
                Some(crate::runtime::process_start_ticks(pid).expect("a live process has a start time")),
                "the snapshot carries the instance of the very process that holds the role"
            );
            // …and the PIN asks for more than the snapshot: this
            // stand-in is the system shell with the holder's command
            // line — not this installation's binary.
            let refused = crate::runtime::RestartTarget::pinned(&snapshot, crate::runtime::Role::Holder)
                .err()
                .expect("not this installation's binary: nothing to pin");
            assert!(refused.contains("runs another program's binary"), "{refused}");

            // A plain process behind the record: the role does not
            // hold, so there is nothing to act on.
            let mut plain = std::process::Command::new("sleep").arg("60").spawn().unwrap();
            std::fs::write(&record, format!("{}\n", plain.id())).unwrap();
            assert_eq!(
                crate::runtime::holder_snapshot(),
                None,
                "a live process that is not the holder is no holder snapshot"
            );
            plain.kill().unwrap();
            let _ = plain.wait();

            // A record that names no pid at all.
            std::fs::write(&record, "not a pid\n").unwrap();
            assert_eq!(crate::runtime::holder_snapshot(), None, "an unreadable record is no snapshot");
            assert_eq!(crate::runtime::daemon_snapshot(), None, "no transport record: no transport snapshot");

            std::fs::write(&record, format!("{pid}\n")).unwrap();
            std::fs::remove_file(&record).unwrap();
            assert_eq!(crate::runtime::holder_snapshot(), None, "no record: no snapshot");
        },
    );
    stand_in.kill().unwrap();
    let _ = stand_in.wait();
}

#[test]
fn off_linux_a_target_is_one_process_handle_or_nothing() {
    let src = crate::runtime::RUNTIME_SOURCE;
    let section = |from: &str, to: &str| {
        src.split_once(from)
            .and_then(|(_, rest)| rest.split_once(to))
            .map(|(section, _)| section.to_string())
            .unwrap_or_else(|| panic!("{from:?} is in this file"))
    };
    let windows = section(
        "#[cfg(windows)]\npub(crate) struct RestartTarget {",
        "#[cfg(not(any(target_os = \"linux\", target_os = \"macos\", windows)))]\npub(crate) struct RestartTarget {",
    );
    assert!(
        windows.contains("process: std::os::windows::io::OwnedHandle"),
        "the pin is held: {windows}"
    );
    for on_the_handle in [
        "GetExitCodeProcess(self.handle()",
        "GetProcessTimes(self.handle()",
        "TerminateProcess(self.handle()",
        "WaitForSingleObject(self.handle()",
    ] {
        assert!(
            windows.contains(on_the_handle),
            "{on_the_handle:?} is asked of the pinned handle: {windows}"
        );
    }
    assert_eq!(
        windows.matches("OpenProcess(").count(),
        1,
        "opened once, at the pin, and never again by number: {windows}"
    );
    for by_number in ["kill_process(", "kill("] {
        assert!(!windows.contains(by_number), "nothing reaches a process by number ({by_number:?}): {windows}");
    }

    let nowhere = section(
        "#[cfg(not(any(target_os = \"linux\", target_os = \"macos\", windows)))]\npub(crate) struct RestartTarget {",
        "pub(crate) fn remove_record_if_it_names(",
    );
    assert!(
        nowhere.contains("never: std::convert::Infallible"),
        "cannot be constructed: {nowhere}"
    );
    let pinned = nowhere
        .split("pub(crate) fn pinned(")
        .nth(1)
        .and_then(|rest| rest.split("\n    }\n").next())
        .expect("pinned is in this build too");
    assert!(
        pinned.contains("Err(") && !pinned.contains("Ok("),
        "it only ever refuses: {pinned}"
    );
    // The code of that build, without its comments.
    let code: String = nowhere
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for ending in [
        "libc::",
        "kill(",
        "kill_process(",
        "signal(",
        "TerminateProcess(",
        "is_process_running(",
    ] {
        assert!(!code.contains(ending), "nothing ends anything here ({ending:?}): {code}");
    }
}
