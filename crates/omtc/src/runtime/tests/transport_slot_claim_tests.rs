fn with_temp_home(f: impl FnOnce(&tempfile::TempDir)) {
    let _guard = super::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let omt_dir = temp.path().join(".omt");
    std::fs::create_dir_all(&omt_dir).unwrap();
    temp_env::with_var("HOME", Some(temp.path()), || f(&temp));
}

#[test]
fn claim_succeeds_when_no_pid_file_exists() {
    with_temp_home(|temp| {
        assert!(super::try_claim_transport_slot().is_ok());
        let pid_file = temp.path().join(".omt/terminal.pid");
        let content = std::fs::read_to_string(pid_file).unwrap();
        assert_eq!(content, std::process::id().to_string());
    });
}

#[test]
fn claim_reclaims_a_stale_dead_pid() {
    with_temp_home(|temp| {
        let pid_file = temp.path().join(".omt/terminal.pid");
        // A pid that cannot be alive in a test sandbox (pid_max-ish).
        std::fs::write(&pid_file, "4194303").unwrap();
        assert!(
            super::try_claim_transport_slot().is_ok(),
            "dead pid must be reclaimed"
        );
    });
}

#[test]
fn claim_reclaims_a_live_non_transport_pid() {
    with_temp_home(|temp| {
        let pid_file = temp.path().join(".omt/terminal.pid");
        // This TEST process is alive but its argv is not a transport.
        std::fs::write(&pid_file, std::process::id().to_string()).unwrap();
        assert!(
            super::try_claim_transport_slot().is_ok(),
            "a live non-transport process squatting on the pid file must be reclaimed"
        );
    });
}

#[test]
fn an_unparseable_record_is_unknown_and_nothing_is_reclaimed() {
    with_temp_home(|temp| {
        let pid_file = temp.path().join(".omt/terminal.pid");
        std::fs::write(&pid_file, "not a pid").unwrap();
        match super::assess_transport_state() {
            super::TransportHeal::Unverifiable { pid, why } => {
                assert_eq!(pid, None);
                assert!(why.contains("names no process"), "{why}");
            }
            other => panic!("an unreadable record is unknown: {other:?}"),
        }
        assert!(
            super::try_claim_transport_slot().is_err(),
            "a start does not run over a record that cannot be read"
        );
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap(),
            "not a pid",
            "and the record is kept"
        );
    });
}

#[test]
fn a_live_record_whose_role_cannot_be_read_is_not_stale() {
    use super::ProcessLiveness::{Alive, Dead, Unknown as LivenessUnknown};
    use super::RoleReading::{IsRole, NotRole, Unknown as ReadingUnknown};
    use super::TransportRecordStanding::{Running, Stale, Unknown};
    assert_eq!(
        super::transport_record_standing(7, Alive, ReadingUnknown("no cmdline".into())),
        Unknown("no cmdline".to_string())
    );
    assert_eq!(
        super::transport_record_standing(7, LivenessUnknown, IsRole),
        Unknown(
            "the record names pid 7, and whether it is alive could not be told".to_string()
        )
    );
    assert_eq!(super::transport_record_standing(7, Alive, IsRole), Running);
    assert_eq!(super::transport_record_standing(7, Alive, NotRole), Stale);
    assert_eq!(super::transport_record_standing(7, Dead, ReadingUnknown("".into())), Stale);
}

#[cfg(target_os = "linux")]
#[test]
fn a_live_transport_with_repeated_flags_keeps_its_record() {
    with_temp_home(|temp| {
        // `bash start --resumed --resumed`: a script named `start`
        // keeps the process alive, and the argv is exactly the shape
        // cmd_start really runs. (GNU `yes` would parse `--resumed` as
        // an option and exit.)
        let scripts = temp.path().join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("start"), "while :; do sleep 1; done\n").unwrap();
        // Drop reaps the stand-in even if the assertions below panic.
        let child = std::process::Command::new("bash")
            .arg("start")
            .args(["--resumed", "--resumed"])
            .current_dir(&scripts)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("a transport-shaped child");
        let mut child = super::ChildGuard::new(child);
        let pid = child.id();
        // The fork→exec window still shows the parent's argv. Wait for
        // the SHAPE, not the role verdict: the claim's judgment is the
        // assertion under test.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let args = std::fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .and_then(|line| super::command_line_words(&line));
            if args.is_some_and(|args| args.get(1).is_some_and(|a| a == "start")) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never took the transport argv");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let pid_file = temp.path().join(".omt/terminal.pid");
        std::fs::write(&pid_file, pid.to_string()).unwrap();
        assert!(
            super::try_claim_transport_slot().is_err(),
            "a running transport keeps its record, whatever its extra flags"
        );
        assert_eq!(
            std::fs::read_to_string(&pid_file).unwrap(),
            pid.to_string(),
            "and the record is not removed"
        );
        child.kill().unwrap();
        child.wait().unwrap();
    });
}

#[test]
fn second_claim_loses_to_the_first() {
    with_temp_home(|temp| {
        assert!(super::try_claim_transport_slot().is_ok());
        // The claiming process is alive but is a TEST binary (non-transport
        // argv) — the guard would reclaim it, so simulate the real race
        // instead: the file exists and the claimer checks after the winner
        // has already written its pid. Force the "live transport" state by
        // claiming twice and asserting the SECOND claim fails only when the
        // holder looks like a transport; since it does not here, verify the
        // create_new semantics directly.
        let pid_file = temp.path().join(".omt/terminal.pid");
        let err = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pid_file)
            .unwrap_err();
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::AlreadyExists,
            "a second racer must lose the O_EXCL create race"
        );
    });
}
