#[cfg(target_os = "linux")]
use super::*;

#[test]
fn the_holder_command_line_is_judged_on_its_raw_bytes() {
    use crate::runtime::ArgvVerdict::{HolderRole, OtherCommand, Unreadable};
    use crate::runtime::argv_verdict_from;
    assert_eq!(argv_verdict_from(b""), Unreadable, "exited: nothing left to judge");
    assert_eq!(argv_verdict_from(b"/opt/omtc\0pty-holder\0"), HolderRole);
    assert_eq!(
        argv_verdict_from(b"/opt/omtc\0pty-holder"),
        OtherCommand,
        "no final NUL: not the kernel's record of a plain exec"
    );
    assert_eq!(
        argv_verdict_from(b"/opt/omtc\0pty-holder\0\0"),
        OtherCommand,
        "an empty argument after the role is still an argument"
    );
    assert_eq!(
        argv_verdict_from(b"/opt/omtc\0\0pty-holder\0"),
        OtherCommand,
        "an empty args[1] is not the role"
    );
    assert_eq!(argv_verdict_from(b"/opt/omtc\0pty-holder\0extra\0"), OtherCommand);
    assert_eq!(argv_verdict_from(b"\0pty-holder\0"), OtherCommand, "no program named");
    assert_eq!(argv_verdict_from(b"/opt/omtc\0daemon\0"), OtherCommand);
    assert_eq!(argv_verdict_from(b"/opt/omtc\0"), OtherCommand);
}

#[cfg(target_os = "linux")]
#[test]
fn an_empty_argument_does_not_make_a_holder() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let probe = fake_holder(temp.path());
    let bash = binary_of(probe.pid());
    drop(probe);
    // A program that ignores its operands as far as it can and blocks on
    // stdin: it takes an empty argument without leaving.
    let tee = {
        let mut command = std::process::Command::new("tee");
        command.arg("/dev/null").env("HOME", temp.path());
        let probe = ParkedChild::spawn(command);
        let tee = binary_of(probe.pid());
        drop(probe);
        tee
    };

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        link_shell_at(&omt_common::paths::omtc_run_path(), temp.path(), &bash);
        link_shell_at(&omt_common::paths::omtc_run_stale_path(), temp.path(), &tee);
        let record = temp.path().join(".omt").join("pty-holder.pid");

        // `omtc pty-holder ""`: the role, then an empty argument.
        let script_dir = stand_in_script();
        let mut command = std::process::Command::new("bash");
        command
            .args(["-c", "exec -a omtc bash pty-holder ''"])
            .current_dir(script_dir.path())
            .env("HOME", temp.path());
        let trailing = ParkedChild::spawn_with_script_dir(command, Some(script_dir));
        trailing.wait_for_argv(&[b"omtc", b"pty-holder", b""]).unwrap();

        // `omtc "" pty-holder`: an empty args[1]. `tee` complains about
        // the empty operand, then copies stdin (the test's pipe).
        let scratch = tempfile::TempDir::new().unwrap();
        let mut command = std::process::Command::new("bash");
        command
            .args(["-c", "exec -a omtc tee '' pty-holder"])
            .current_dir(scratch.path())
            .env("HOME", temp.path())
            .stdout(std::process::Stdio::null());
        let middle = ParkedChild::spawn_with_script_dir(command, None);
        middle.wait_for_argv(&[b"omtc", b"", b"pty-holder"]).unwrap();

        for (what, stand_in) in [("after the role", &trailing), ("before the role", &middle)] {
            let pid = stand_in.pid();
            assert_eq!(
                crate::runtime::holder_pid_identity(pid),
                Foreign,
                "an empty argument {what}: not the holder's command line"
            );
            std::fs::write(&record, pid.to_string()).unwrap();
            assert!(
                crate::runtime::PinnedHolder::pin(pid, crate::runtime::process_start_ticks(pid)).is_none(),
                "an empty argument {what}: nothing may be pinned to it"
            );
            assert!(ParkedChild::proc_stat(pid).is_some(), "and it was left alone");
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_of_this_installations_binary_stays_ours_across_an_upgrade() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let probe = fake_holder(temp.path());
    let shell = binary_of(probe.pid());
    drop(probe);

    let slot = temp.path().join(".omt").join("omtc-run");
    install_shell_at(&slot, temp.path(), &shell);
    let from_slot = fake_holder_from(&slot, temp.path());
    let elsewhere = temp.path().join("elsewhere").join("not-omtc");
    install_shell_at(&elsewhere, temp.path(), &shell);
    let elsewhere_holder = fake_holder_from(&elsewhere, temp.path());
    let slot_pid = from_slot.pid();
    let instance = crate::runtime::process_start_ticks(slot_pid).unwrap();

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        let record = temp.path().join(".omt").join("pty-holder.pid");
        std::fs::write(&record, slot_pid.to_string()).unwrap();
        let paths = |installation: &[crate::runtime::InstallationBinary]| {
            installation
                .iter()
                .filter_map(|ours| ours.path.clone())
                .collect::<Vec<_>>()
        };
        let installation = crate::runtime::installation_binaries();
        let listed = paths(&installation);
        assert!(listed.contains(&slot), "the launcher slot: {listed:?}");
        // This process's own binary is listed
        // by what it IS — and under no path of its own.
        let own_image = crate::runtime::PinnedImage::of_process(None).expect("this process's image");
        assert!(
            installation.iter().any(|ours| ours.path.is_none()
                && matches!(ours.file, crate::runtime::SlotFile::There(file) if file == own_image.file)),
            "and this process's own binary: {installation:?}"
        );
        assert_eq!(listed.len(), 3, "only the three configured paths are listed as paths: {listed:?}");

        assert_eq!(crate::runtime::holder_pid_identity(slot_pid), Ours);
        assert!(crate::runtime::PinnedHolder::pin(slot_pid, Some(instance)).is_some());

        // The upgrade: the slot now holds a new file; the holder keeps
        // running the old one.
        install_shell_at(&slot, temp.path(), &shell);
        assert!(
            std::fs::read_link(format!("/proc/{slot_pid}/exe"))
                .unwrap()
                .to_string_lossy()
                .ends_with(" (deleted)"),
            "precondition: the old file was replaced underneath the holder"
        );
        assert_eq!(crate::runtime::holder_pid_identity(slot_pid), Ours, "still this installation's holder");
        assert!(crate::runtime::PinnedHolder::pin(slot_pid, Some(instance)).is_some());

        // The slot the launcher moves aside for a live worker.
        let stale = temp.path().join(".omt").join("omtc-run.stale");
        install_shell_at(&stale, temp.path(), &shell);
        let from_stale = fake_holder_from(&stale, temp.path());
        assert_eq!(crate::runtime::holder_pid_identity(from_stale.pid()), Ours);

        // The same binary, somewhere else: another program as far as
        // this installation is concerned.
        assert_eq!(crate::runtime::holder_pid_identity(elsewhere_holder.pid()), Foreign);

        // A real file NAMED like a deleted image of the
        // slot. It exists, so it is a file like any other — the slot's
        // path with the kernel's marker stripped is not where it ran
        // from.
        let marked = temp.path().join(".omt").join("omtc-run (deleted)");
        install_shell_at(&marked, temp.path(), &shell);
        let literal = fake_holder_from(&marked, temp.path());
        assert_eq!(
            std::fs::read_link(format!("/proc/{}/exe", literal.pid())).unwrap(),
            marked,
            "precondition: the kernel reports the file's own name, marker and all"
        );
        assert_eq!(
            crate::runtime::holder_pid_identity(literal.pid()),
            Foreign,
            "a file named …omtc-run (deleted) is not an image of …omtc-run"
        );
        std::fs::write(&record, literal.pid().to_string()).unwrap();
        assert!(
            crate::runtime::PinnedHolder::pin(literal.pid(), crate::runtime::process_start_ticks(literal.pid()))
                .is_none(),
            "nothing may be pinned to it"
        );

        // An image kept alive under an installation path while its own
        // name went away (a hard link made, then the old name removed):
        // the kernel marks its OLD path deleted, the file lives on as one
        // of the installation's — which is what decides.
        let origin = temp.path().join("elsewhere").join("origin");
        install_shell_at(&origin, temp.path(), &shell);
        let linked_in = fake_holder_from(&origin, temp.path());
        let linked_in_pid = linked_in.pid();
        std::fs::hard_link(&origin, temp.path().join(".omt").join("omtc")).unwrap();
        std::fs::remove_file(&origin).unwrap();
        let gone_name = |pid: u32| {
            use std::os::unix::fs::MetadataExt;
            let link = format!("/proc/{pid}/exe");
            let shown = std::fs::read_link(&link).unwrap().to_string_lossy().into_owned();
            let links = std::fs::metadata(&link).unwrap().nlink();
            (shown, links)
        };
        assert_eq!(
            gone_name(linked_in_pid),
            (origin.to_string_lossy().into_owned() + " (deleted)", 1),
            "precondition: the old path carries the marker, the file still exists"
        );
        assert_eq!(crate::runtime::holder_pid_identity(linked_in_pid), Ours);

        // The same shape OUTSIDE the installation: the marker sits on the
        // stale slot's path, which the file no longer is.
        std::fs::hard_link(&stale, temp.path().join("elsewhere").join("gone.stale")).unwrap();
        std::fs::remove_file(&stale).unwrap();
        assert_eq!(
            gone_name(from_stale.pid()),
            (stale.to_string_lossy().into_owned() + " (deleted)", 1)
        );
        assert_eq!(crate::runtime::holder_pid_identity(from_stale.pid()), Foreign);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn test_owned_children_do_not_outlive_a_failing_test() {
    let temp = tempfile::TempDir::new().unwrap();
    let holder = fake_holder(temp.path());
    let sleeper = {
        let mut command = std::process::Command::new("sleep");
        command.arg("600");
        ParkedChild::spawn(command)
    };
    let (holder_pid, sleeper_pid) = (holder.pid(), sleeper.pid());
    assert!(ParkedChild::proc_stat(holder_pid).is_some());
    assert!(ParkedChild::proc_stat(sleeper_pid).is_some());

    // An assertion failing mid-test unwinds through the guards.
    let boom = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _holder = holder;
        let _sleeper = sleeper;
        panic!("simulated assertion failure")
    }));
    assert!(boom.is_err());

    // Both are gone — not left running, not left as zombies.
    assert!(
        ParkedChild::proc_stat(holder_pid).is_none(),
        "the fake holder outlived the failed test"
    );
    assert!(
        ParkedChild::proc_stat(sleeper_pid).is_none(),
        "the sleeper outlived the failed test"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_parked_child_exits_on_its_own_once_the_test_process_is_gone() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut holder = fake_holder(temp.path());
    holder.pipe.take();
    let mut left = std::time::Duration::from_secs(2);
    let exited = loop {
        if holder.child.try_wait().unwrap().is_some() {
            break true;
        }
        if left.is_zero() {
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        left = left.saturating_sub(std::time::Duration::from_millis(20));
    };
    assert!(exited, "the fake holder kept running without the test");
}

/// A stand-in is waited for by TIME, not by a
/// fixed number of looks. The final exec is held back on purpose here
/// for longer than any run of sleepless reads takes, so a wait that
/// spins fails this test every time instead of once in eight.
#[cfg(target_os = "linux")]
#[test]
fn a_stand_in_is_waited_for_however_long_its_exec_takes() {
    use std::time::{Duration, Instant};
    let temp = tempfile::TempDir::new().unwrap();
    let script_dir = stand_in_script();
    let mut command = std::process::Command::new("bash");
    command
        .args(["-c", "sleep 0.4; exec -a omtc bash pty-holder"])
        .current_dir(script_dir.path())
        .env("HOME", temp.path());
    let started = Instant::now();
    let child = park_and_wait_for_argv(command, Some(script_dir), &[b"omtc", b"pty-holder"]);
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "the final exec was not held back"
    );
    assert_eq!(
        child.argv(),
        Some(vec![b"omtc".to_vec(), b"pty-holder".to_vec()])
    );

    // The wait compares the WHOLE command line. With the expected one
    // off it gives up at its limit, and says what it saw…
    let wrong =
        child.wait_for_argv_within(&[b"omtc", b"daemon"], Duration::from_millis(150));
    let err = wrong.expect_err("the command line is not the expected one");
    assert!(
        err.contains("the limit passed") && err.contains("pty-holder"),
        "{err}"
    );

    // …and a command line with MORE on it than expected is not the
    // expected one, whatever its first arguments say.
    let script_dir = stand_in_script();
    let mut command = std::process::Command::new("bash");
    command
        .args(["-c", "sleep 0.4; exec -a omtc bash pty-holder extra"])
        .current_dir(script_dir.path())
        .env("HOME", temp.path());
    let chatty =
        park_and_wait_for_argv(command, Some(script_dir), &[b"omtc", b"pty-holder", b"extra"]);
    let err = chatty
        .wait_for_argv_within(&[b"omtc", b"pty-holder"], Duration::from_millis(150))
        .expect_err("a longer command line is not the expected one");
    assert!(err.contains("omtc pty-holder extra"), "{err}");

    // A child that exits before it ever takes the argv ends the wait at
    // once, long before the limit.
    let gone = ParkedChild::spawn({
        let mut command = std::process::Command::new("sleep");
        command.arg("0.1").env("HOME", temp.path());
        command
    });
    let started = Instant::now();
    let err = gone
        .wait_for_argv_within(&[b"never"], Duration::from_secs(5))
        .expect_err("an exited child takes no argv");
    assert!(err.contains("exited before"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(4), "took {:?}", started.elapsed());
}

#[cfg(target_os = "linux")]
#[test]
fn holder_record_dir_follows_home_and_ignores_omt_dir() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let env = |entries: &[(&str, &str)]| -> Vec<u8> {
        let mut block = Vec::new();
        for (key, value) in entries {
            block.extend_from_slice(format!("{key}={value}").as_bytes());
            block.push(0);
        }
        block
    };
    let dir_of = |block: &[u8]| {
        crate::runtime::holder_record_dir_from_env(block)
            .map(|dir| crate::runtime::normalize_scope(&dir.to_string_lossy()))
    };
    assert_eq!(
        dir_of(&env(&[("HOME", "/home/u"), ("OMT_DIR", "/elsewhere")])),
        Some("/home/u/.omt".to_string())
    );
    assert_eq!(
        dir_of(&env(&[("USERPROFILE", "/users/u")])),
        Some("/users/u/.omt".to_string())
    );
    assert_eq!(dir_of(&[]), Some(".omt".to_string()));

    // This process, read the way another process would be read, names
    // the directory of the pid path in use.
    let own = std::fs::read("/proc/self/environ").unwrap();
    assert_eq!(
        crate::runtime::holder_record_dir_from_env(&own).as_deref(),
        crate::runtime::holder_record_dir().as_deref()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn each_role_uses_the_directory_rule_of_its_writer() {
    use crate::runtime::{Role, role_record_directory_from_env, role_record_directory_of_environment};
    let block = |entries: &[(&str, &str)]| -> Vec<u8> {
        let mut block = Vec::new();
        for (key, value) in entries {
            block.extend_from_slice(format!("{key}={value}").as_bytes());
            block.push(0);
        }
        block
    };
    let dir = |entries: &[(&str, &str)], role| {
        role_record_directory_from_env(&block(entries), role)
            .map(|dir| crate::runtime::normalize_scope(&dir.to_string_lossy()))
    };
    // Holder and transport: HOME first, OMT_DIR ignored.
    for role in [Role::Holder, Role::Transport] {
        assert_eq!(
            dir(&[("HOME", "/home/u"), ("USERPROFILE", "/users/u"), ("OMT_DIR", "/elsewhere")], role),
            Some("/home/u/.omt".to_string()),
            "{role:?}: HOME, not OMT_DIR"
        );
        assert_eq!(
            dir(&[("USERPROFILE", "/users/u"), ("OMT_DIR", "/elsewhere")], role),
            Some("/users/u/.omt".to_string()),
            "{role:?}: USERPROFILE when HOME is unset"
        );
    }
    // The launcher's worker: OMT_DIR wins; without it, HOME on Unix.
    assert_eq!(
        dir(&[("HOME", "/home/u"), ("OMT_DIR", "/elsewhere")], Role::SlotWorker),
        Some("/elsewhere".to_string()),
        "the launcher's worker follows OMT_DIR"
    );
    assert_eq!(
        dir(&[("HOME", "/home/u")], Role::SlotWorker),
        Some("/home/u/.omt".to_string()),
        "and HOME without it"
    );
    // issue #16, codex round 11 (finding 4): a set-but-empty OMT_DIR is
    // the WRITER's directory — the process's working directory, which
    // anchors nothing. The verifier used to filter it out and fall back
    // to HOME/.omt, a different directory from the one the records are
    // in. Both sides now share `paths::omt_dir_from`.
    assert_eq!(
        dir(&[("HOME", "/home/u"), ("OMT_DIR", "")], Role::SlotWorker),
        Some(String::new()),
        "an empty OMT_DIR is honoured by the writer and the verifier alike"
    );
    assert_eq!(
        crate::runtime::Role::SlotWorker.record_directory_from(Some(""), Some("/home/u"), None),
        std::path::PathBuf::new(),
        "…and the rule itself yields the relative empty name"
    );

    // Windows environment blocks (pairs, case-insensitive): the
    // launcher's worker uses USERPROFILE even when HOME is set — the
    // rule `omt_common::paths::home_dir` applies there — while the
    // holder and the transport still take HOME first.
    let windows: Vec<(String, String)> = [
        ("HOME", "/home/u"),
        ("USERPROFILE", "/users/u"),
        ("OMT_DIR", "/elsewhere"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();
    let windows_dir = |role| {
        role_record_directory_of_environment(&windows, role)
            .map(|dir| crate::runtime::normalize_scope(&dir.to_string_lossy()))
    };
    assert_eq!(windows_dir(Role::Holder), Some("/home/u/.omt".to_string()));
    assert_eq!(windows_dir(Role::Transport), Some("/home/u/.omt".to_string()));
    assert_eq!(windows_dir(Role::SlotWorker), Some("/elsewhere".to_string()));
    let windows_profile_only: Vec<(String, String)> = [
        ("HOME", "/home/u"),
        ("USERPROFILE", "/users/u"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect();
    assert_eq!(
        role_record_directory_of_environment(&windows_profile_only, Role::SlotWorker)
            .map(|dir| crate::runtime::normalize_scope(&dir.to_string_lossy())),
        Some("/home/u/.omt".to_string()),
        "on this Unix build the launcher's writer takes HOME"
    );
    assert_eq!(
        crate::runtime::launcher_profile_for(Some("/home/u"), Some("/users/u"), true),
        Some("/users/u"),
        "on Windows the launcher's writer takes USERPROFILE, not HOME"
    );
    assert_eq!(
        crate::runtime::launcher_profile_for(Some("/home/u"), Some("/users/u"), false),
        Some("/home/u")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_relative_record_dir_anchors_nothing() {
    use crate::runtime::{anchored_holder_record_dir, holder_record_dir_from_env};
    use std::path::PathBuf;
    let env = |entries: &[&[u8]]| -> Vec<u8> {
        entries
            .iter()
            .flat_map(|entry| entry.iter().copied().chain([0]))
            .collect()
    };
    let anchored = |block: &[u8]| {
        anchored_holder_record_dir(holder_record_dir_from_env(block).unwrap())
    };

    // What the rule says, and that it is relative.
    assert_eq!(holder_record_dir_from_env(&env(&[])), Some(PathBuf::from(".omt")));
    assert_eq!(anchored(&env(&[])), None, "no HOME at all");
    assert_eq!(anchored(&env(&[b"HOME="])), None, "an empty HOME");
    assert_eq!(anchored(&env(&[b"HOME=home/relative"])), None, "a relative HOME");
    // An absolute one anchors.
    assert_eq!(anchored(&env(&[b"HOME=/home/u"])), Some(PathBuf::from("/home/u/.omt")));
    assert_eq!(
        anchored(&env(&[b"USERPROFILE=/users/u"])),
        Some(PathBuf::from("/users/u/.omt")),
        "USERPROFILE when HOME is unset"
    );
    // A HOME that is not UTF-8 is absent to `var`, so the rule moves on.
    assert_eq!(
        anchored(&env(&[b"HOME=\xff\xfe", b"USERPROFILE=/users/u"])),
        Some(PathBuf::from("/users/u/.omt")),
        "an invalid-UTF-8 HOME falls back to USERPROFILE"
    );
    assert_eq!(
        holder_record_dir_from_env(&env(&[b"HOME=\xff\xfe"])),
        Some(PathBuf::from(".omt")),
        "…and to nothing without one"
    );
    // The first entry of a name wins, as with getenv.
    assert_eq!(
        anchored(&env(&[b"HOME=/first", b"HOME=/second"])),
        Some(PathBuf::from("/first/.omt"))
    );
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn an_absolute_record_directory_is_kept_exactly_as_named() {
    use crate::runtime::anchored_record_directory;
    use std::path::PathBuf;
    #[cfg(unix)]
    {
        let kept = anchored_record_directory(PathBuf::from("/")).expect("the root anchors");
        assert_eq!(kept.to_string_lossy(), "/", "the Unix root is absolute and stays itself");
        let kept =
            anchored_record_directory(PathBuf::from("/tmp/x/")).expect("absolute anchors");
        assert_eq!(
            kept.to_string_lossy(),
            "/tmp/x/",
            "no string normalization: the trailing separator stays"
        );
        assert_eq!(anchored_record_directory(PathBuf::from("relative/.omt")), None);
    }
    #[cfg(windows)]
    {
        for root in [r"C:/", r"C:\"] {
            let dir = PathBuf::from(root);
            assert_eq!(
                anchored_record_directory(dir.clone()),
                Some(dir),
                "the drive root stays a drive root"
            );
        }
        assert_eq!(
            anchored_record_directory(PathBuf::from(r"C:")),
            None,
            "a drive-relative name anchors nothing"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_of_a_relative_record_dir_is_not_pinned() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    // The temp directory, spelled relative to the test's working
    // directory: nothing is ever written outside it.
    let cwd = std::env::current_dir().unwrap();
    let up = std::path::PathBuf::from_iter(
        (1..cwd.components().count()).map(|_| ".."),
    );
    let home = up.join(temp.path().strip_prefix("/").unwrap());
    assert_eq!(
        std::fs::canonicalize(&home).unwrap(),
        std::fs::canonicalize(temp.path()).unwrap(),
        "precondition: the relative spelling IS the temp directory"
    );
    let holder = fake_holder(&home);
    let pid = holder.pid();

    crate::runtime::with_test_home(home.to_str().unwrap(), || {
        let record = crate::runtime::holder::holder_pid_path();
        assert!(
            !record.is_absolute(),
            "precondition: the record path is relative: {}",
            record.display()
        );
        assert_eq!(crate::runtime::holder_record_dir(), None);
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, pid.to_string()).unwrap();
        link_shell_at(&omt_common::paths::omtc_run_path(), &home, &binary_of(pid));
        assert_eq!(
            crate::runtime::holder_pid_identity(pid),
            Ours,
            "everything else fits: the installation's binary and the role"
        );
        assert_eq!(
            crate::runtime::holder_record_dir_of(pid),
            None,
            "the candidate names the same relative directory — which anchors nothing"
        );
        assert!(
            crate::runtime::PinnedHolder::pin(pid, crate::runtime::process_start_ticks(pid)).is_none(),
            "a relative record directory may not get a process killed"
        );
        assert!(ParkedChild::proc_stat(pid).is_some(), "and it was left alone");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_installation_path_that_cannot_be_looked_at_leaves_the_identity_open() {
    use crate::runtime::SlotFile;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let locked = temp.path().join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    let probe = fake_holder(temp.path());
    let shell = binary_of(probe.pid());
    drop(probe);
    let elsewhere = temp.path().join("elsewhere").join("not-omtc");
    install_shell_at(&elsewhere, temp.path(), &shell);
    let stranger = fake_holder_from(&elsewhere, temp.path());
    let record = temp.path().join(".omt").join("pty-holder.pid");
    std::fs::write(&record, stranger.pid().to_string()).unwrap();

    let mode = |set: u32| {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&locked).unwrap().permissions();
        perms.set_mode(set);
        std::fs::set_permissions(&locked, perms).unwrap();
    };
    mode(0o000);
    let verdict = temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", Some(locked.to_str().unwrap())),
        ],
        || {
            let slots = crate::runtime::installation_binaries();
            assert_eq!(slots.len(), 4, "three launcher files and this process's own image");
            assert!(
                slots[..3].iter().all(|ours| matches!(
                    ours.file,
                    SlotFile::Unverifiable(std::io::ErrorKind::PermissionDenied)
                )),
                "precondition: nothing can be said about the launcher files: {slots:?}"
            );
            let while_locked = crate::runtime::holder_pid_identity(stranger.pid());
            mode(0o755);
            let once_readable = crate::runtime::holder_pid_identity(stranger.pid());
            (while_locked, once_readable)
        },
    );
    assert_eq!(
        verdict,
        (Unknown, Foreign),
        "locked: not this installation's to say; readable and empty: verifiably another program's"
    );
    assert!(ParkedChild::proc_stat(stranger.pid()).is_some(), "and it was left alone");
}

#[cfg(target_os = "linux")]
#[test]
fn installation_paths_survive_a_home_that_cannot_be_resolved() {
    use crate::runtime::InstallationBinary;
    use std::os::unix::ffi::OsStringExt;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    // This process's own image, as the installation lists it: by what it
    // is, under no path (issue #16, codex round 6 — it is not looked up
    // by any path helper, and its path vouches for nothing). It is
    // listed whatever `HOME` says.
    let own = || {
        let file = std::fs::metadata(std::env::current_exe().unwrap()).unwrap();
        use std::os::unix::fs::MetadataExt;
        InstallationBinary {
            path: None,
            file: crate::runtime::SlotFile::There(crate::runtime::FileId {
                device: file.dev(),
                inode: file.ino(),
            }),
        }
    };
    temp_env::with_vars([("HOME", None::<&str>), ("OMT_DIR", None::<&str>)], || {
        assert!(
            crate::runtime::installation_binary_paths().is_empty(),
            "no HOME: none of the path helpers may be asked"
        );
        assert_eq!(
            crate::runtime::installation_binaries(),
            vec![own()],
            "no HOME: only this process's own binary"
        );
        temp_env::with_var(
            "OMT_DIR",
            Some(std::ffi::OsString::from_vec(vec![0xff, 0xfe])),
            || {
                assert!(
                    crate::runtime::installation_binary_paths().is_empty(),
                    "an OMT_DIR that is not UTF-8 overrides nothing"
                );
            },
        );
        temp_env::with_var("OMT_DIR", Some("/elsewhere/omt"), || {
            let launcher = [
                std::path::PathBuf::from("/elsewhere/omt/omtc-run"),
                std::path::PathBuf::from("/elsewhere/omt/omtc-run.stale"),
                std::path::PathBuf::from("/elsewhere/omt/omtc"),
            ];
            assert_eq!(
                crate::runtime::installation_binary_paths(),
                launcher,
                "a readable OMT_DIR names the launcher files"
            );
            let listed: Vec<std::path::PathBuf> = crate::runtime::installation_binaries()
                .iter()
                .filter_map(|ours| ours.path.clone())
                .collect();
            assert_eq!(
                listed,
                launcher,
                "the launcher files under their paths — and nothing else under a path"
            );
            assert_eq!(crate::runtime::installation_binaries(), launcher.into_iter().map(|path| InstallationBinary { path: Some(path), file: crate::runtime::SlotFile::Absent }).chain([own()]).collect::<Vec<_>>());
        });
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_of_another_home_is_another_instance_even_with_the_same_omt_dir() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let other_home = tempfile::TempDir::new().unwrap();
    let shared_omt_dir = tempfile::TempDir::new().unwrap();
    let shared = shared_omt_dir.path().to_str().unwrap();

    let holder = fake_holder_in(temp.path(), &[("OMT_DIR", shared)]);
    let outsider = fake_holder_in(other_home.path(), &[("OMT_DIR", shared)]);
    let ticks = crate::runtime::process_start_ticks;
    let (holder_pid, outsider_pid) = (holder.pid(), outsider.pid());
    let (holder_instance, outsider_instance) = (
        ticks(holder_pid).unwrap(),
        ticks(outsider_pid).unwrap(),
    );

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", Some(shared)),
        ],
        || {
            let record = temp.path().join(".omt").join("pty-holder.pid");
            // The stand-ins are shells; with OMT_DIR set, this
            // installation's launcher slot lives under it.
            link_shell_at(
                &omt_common::paths::omtc_run_path(),
                shared_omt_dir.path(),
                &binary_of(holder_pid),
            );
            std::fs::write(&record, holder_pid.to_string()).unwrap();
            assert!(
                crate::runtime::PinnedHolder::pin(holder_pid, Some(holder_instance)).is_some(),
                "the holder of this HOME pins"
            );

            std::fs::write(&record, outsider_pid.to_string()).unwrap();
            assert!(
                crate::runtime::PinnedHolder::pin(outsider_pid, Some(outsider_instance)).is_none(),
                "another HOME is another holder instance, whatever OMT_DIR says"
            );
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_holder_with_the_same_home_pins_whatever_its_omt_dir() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let other_omt_dir = tempfile::TempDir::new().unwrap();

    // This process has no OMT_DIR; the holder was started with one.
    let holder = fake_holder_in(
        temp.path(),
        &[("OMT_DIR", other_omt_dir.path().to_str().unwrap())],
    );
    let pid = holder.pid();
    let instance = crate::runtime::process_start_ticks(pid).unwrap();

    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let record = temp.path().join(".omt").join("pty-holder.pid");
            // The stand-ins are shells: make the shell one of this
            // installation's binaries, as the launcher slot.
            link_shell_at(
                &omt_common::paths::omtc_run_path(),
                temp.path(),
                &binary_of(pid),
            );
            std::fs::write(&record, pid.to_string()).unwrap();
            assert!(
                crate::runtime::PinnedHolder::pin(pid, Some(instance)).is_some(),
                "the same HOME is the same holder instance: OMT_DIR does not move the record"
            );
        },
    );
}

#[test]
fn on_windows_only_a_read_exit_code_decides() {
    use crate::runtime::liveness_from_exit_code_query as liveness;
    use crate::runtime::ProcessLiveness::{Alive, Dead, Unknown};
    assert_eq!(liveness(None, Some(259)), Alive, "STILL_ACTIVE");
    assert_eq!(liveness(None, Some(0)), Dead, "exited, code 0");
    assert_eq!(liveness(None, Some(1)), Dead);
    assert_eq!(
        liveness(None, None),
        Unknown,
        "opened, but the exit code was not read: no evidence either way"
    );
    assert_eq!(
        liveness(Some(87), None),
        Dead,
        "ERROR_INVALID_PARAMETER: no such pid (0 included)"
    );
    assert_eq!(liveness(Some(5), None), Alive, "ERROR_ACCESS_DENIED: there is one");
    assert_eq!(
        liveness(Some(87), Some(259)),
        Dead,
        "not opened: an exit code cannot say otherwise"
    );
    assert_eq!(
        liveness(Some(6), None),
        Unknown,
        "ERROR_INVALID_HANDLE, or anything else"
    );
}

#[cfg(unix)]
#[test]
fn process_liveness_tells_gone_from_could_not_tell() {
    use crate::runtime::ProcessLiveness::{Alive, Dead, Unknown};
    use crate::runtime::{liveness_from_signal_probe, record_needs_judgement};
    let os = |errno| Some(std::io::Error::from_raw_os_error(errno));
    assert_eq!(liveness_from_signal_probe(true, false, None), Alive);
    assert_eq!(
        liveness_from_signal_probe(true, true, None),
        Dead,
        "a process that has exited and only waits to be reaped is gone"
    );
    assert_eq!(liveness_from_signal_probe(false, false, os(libc::ESRCH)), Dead);
    assert_eq!(
        liveness_from_signal_probe(false, false, os(libc::EPERM)),
        Alive,
        "not ours to signal — but there"
    );
    assert_eq!(liveness_from_signal_probe(false, false, os(libc::EINVAL)), Unknown);
    assert_eq!(liveness_from_signal_probe(false, false, None), Unknown);
    assert!(!record_needs_judgement(Dead));
    assert!(
        record_needs_judgement(Alive) && record_needs_judgement(Unknown),
        "what could not be told is judged like alive"
    );

    assert_eq!(crate::runtime::process_liveness(std::process::id()), Alive);
    assert_eq!(
        crate::runtime::process_liveness(0),
        Dead,
        "no record may name pid 0, and none may be blocked on it"
    );

    // A number no single process can have — 0,
    // or more than a `pid_t` holds (it turns negative, and `kill(2)` asks
    // about a process GROUP) — is "no such process". A bad record must
    // not block every command for good.
    for (what, pid) in [
        ("u32::MAX", u32::MAX),
        ("i32::MAX + 1", i32::MAX as u32 + 1),
        ("sign bit set", (1 << 31) | 12345),
    ] {
        assert_eq!(crate::runtime::single_process_pid(pid), None, "{what}: no single process");
        assert_eq!(crate::runtime::process_liveness(pid), Dead, "{what}");
    }
    // A positive pid_t above what the kernel hands out is simply absent.
    assert_eq!(crate::runtime::single_process_pid(i32::MAX as u32), Some(i32::MAX));
    assert_eq!(crate::runtime::process_liveness(i32::MAX as u32), Dead);

    // A child that has exited and was not reaped yet: gone for good,
    // though `kill(pid, 0)` still succeeds for it.
    #[cfg(target_os = "linux")]
    {
        let state_of = |pid: u32| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, after)| after.trim_start().chars().next())
            })
        };
        let mut child = std::process::Command::new("sleep")
            .arg("0")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let exited = child.id();
        let mut seen = None;
        for _ in 0..200 {
            seen = state_of(exited);
            if seen == Some('Z') || seen.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            matches!(seen, Some('Z') | None),
            "the child neither exited nor became a zombie: {seen:?}"
        );
        assert_eq!(
            crate::runtime::process_liveness(exited),
            Dead,
            "an exited process is gone whether or not it was reaped yet (state {seen:?})"
        );
        let _ = child.wait();
    }
}
