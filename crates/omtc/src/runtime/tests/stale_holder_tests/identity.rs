use super::*;

#[test]
fn an_answering_holder_is_reused_whatever_the_pid_looks_like() {
    assert_eq!(decide_stale_holder(Ours, Ready, false), Keep);
    assert_eq!(decide_stale_holder(Foreign, Ready, false), Keep);
    assert_eq!(decide_stale_holder(Unknown, Ready, false), Keep);
    // An answering holder is not "still starting" either.
    assert_eq!(decide_stale_holder(Ours, Ready, true), Keep);
}

#[test]
fn a_dropped_probe_never_gets_the_holder_killed() {
    // The Windows port-flood shape: the pid IS the holder, its
    // listener is up, only the probe connections are being dropped.
    assert_eq!(decide_stale_holder(Ours, NoAnswer, false), Refuse);
    assert_eq!(decide_stale_holder(Unknown, NoAnswer, false), Refuse);
}

#[test]
fn a_gone_listener_recycles_only_a_verified_holder() {
    assert_eq!(decide_stale_holder(Ours, ListenerGone, false), KillAndRespawn);
    // An uninspectable pid may be an innocent recycled pid.
    assert_eq!(decide_stale_holder(Unknown, ListenerGone, false), Refuse);
}

#[test]
fn a_foreign_pid_is_never_killed() {
    // A stale pid file naming some other live program: never the
    // process — and not its record either.
    assert_eq!(decide_stale_holder(Foreign, ListenerGone, false), Refuse);
    assert_eq!(decide_stale_holder(Foreign, NoAnswer, false), Refuse);
}

#[test]
fn a_foreign_pid_keeps_its_record_even_when_the_listener_is_gone() {
    use crate::runtime::{holder_left_alone_message, HolderProbe};
    // Both sides of the comparison read HOME-derived paths; other tests
    // repoint HOME under the shared lock, so this one takes it too (it
    // used to flake when a repointed window fell between the two reads).
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    assert_eq!(decide_stale_holder(Foreign, ListenerGone, false), Refuse);
    let message = holder_left_alone_message(4242, HolderProbe::ListenerGone, Foreign);
    let record = crate::runtime::holder::holder_pid_path().display().to_string();
    assert!(message.contains(&record), "names the record to clear: {message}");
    assert!(message.contains("record kept"), "{message}");

    // The live-holder branch removes no record at all.
    let source = crate::runtime::RUNTIME_SOURCE;
    let after_match = ["match decide_stale_holder(identity, probe, false) {"].concat();
    let branch = source
        .split(&after_match)
        .nth(1)
        .expect("the live-holder branch is in this file")
        .split("let exe = original_exe_path()?;")
        .next()
        .unwrap();
    assert!(!branch.is_empty());
    assert!(
        !branch.contains(&["remove", "_pid_file"].concat()),
        "the branch clears a pid record again: {branch}"
    );
    assert!(
        !branch.contains(&["remove", "_file("].concat()),
        "the branch deletes files again: {branch}"
    );
}

#[test]
fn a_foreign_pid_keeps_its_record_while_the_probe_is_inconclusive() {
    assert_eq!(decide_stale_holder(Foreign, NoAnswer, false), Refuse);
    // A verified holder role is still required on top of "gone" for
    // the one destructive action.
    assert_eq!(decide_stale_holder(Unknown, ListenerGone, false), Refuse);
    assert_eq!(decide_stale_holder(Unknown, NoAnswer, false), Refuse);
    assert_eq!(decide_stale_holder(Ours, NoAnswer, false), Refuse);
}

#[test]
fn an_omtc_image_does_not_prove_the_holder_role() {
    use crate::runtime::holder_identity_from_image;
    assert_eq!(holder_identity_from_image(Some(false)), Foreign);
    assert_eq!(
        holder_identity_from_image(Some(true)),
        Unknown,
        "our own image must never add up to `Ours`"
    );
    assert_eq!(holder_identity_from_image(None), Unknown);
}

#[test]
fn the_holder_role_needs_the_argv_and_this_installations_binary() {
    use crate::runtime::holder_identity_from_evidence;
    use crate::runtime::ArgvVerdict::{HolderRole, OtherCommand, Unreadable};
    use crate::runtime::ExeIdentity::{Installation, Other, Unreadable as UnreadableExe};
    assert_eq!(holder_identity_from_evidence(HolderRole, Installation), Ours);
    assert_eq!(
        holder_identity_from_evidence(HolderRole, Other),
        Foreign,
        "`pty-holder` on another program's binary is a claim, not the role"
    );
    assert_eq!(holder_identity_from_evidence(HolderRole, UnreadableExe), Unknown);
    for exe in [Installation, Other, UnreadableExe] {
        assert_eq!(holder_identity_from_evidence(OtherCommand, exe), Foreign);
        assert_eq!(holder_identity_from_evidence(Unreadable, exe), Unknown);
    }
    assert_eq!(decide_stale_holder(Unknown, ListenerGone, false), Refuse);
}

#[cfg(all(unix, not(target_os = "linux")))]
#[test]
fn without_an_argv_query_no_process_is_ours() {
    assert_eq!(crate::runtime::holder_pid_identity(std::process::id()), Unknown);
}

#[cfg(target_os = "linux")]
#[test]
fn process_start_ticks_identifies_a_live_instance() {
    let me = std::process::id();
    let a = crate::runtime::process_start_ticks(me).expect("this process has a starttime");
    let b = crate::runtime::process_start_ticks(me).expect("…and it does not change");
    assert_eq!(a, b);

    let mut child = std::process::Command::new("sleep")
        .arg("0")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let child_pid = child.id();
    assert!(crate::runtime::process_start_ticks(child_pid).is_some());
    child.wait().unwrap();
    // Reaped: the pid is no longer a process. (Linux hands out pids
    // sequentially, so the number is not reused within this moment.)
    assert_eq!(
        crate::runtime::process_start_ticks(child_pid),
        None,
        "a reaped pid has no start time"
    );
}

/// issue #16, codex round 2, end to end on Linux: right before a
/// holder is killed it is PINNED (a pidfd names the process itself),
/// and the pin is taken only for the pty-holder that was verified —
/// the tracked process instance of this holder directory, running one
/// of this installation's binaries with the exact `pty-holder` command
/// line. The signal then ends exactly that process.
#[cfg(target_os = "linux")]
#[test]
fn pinned_holder_is_exactly_the_verified_holder_of_this_instance() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let other_home = tempfile::TempDir::new().unwrap();

    let mut holder = fake_holder(temp.path());
    let mut successor = fake_holder(temp.path());
    // A pty-holder of ANOTHER holder directory: same user, same binary.
    let mut outsider = fake_holder(other_home.path());
    // A process of this holder directory that is not a pty-holder.
    let mut command = std::process::Command::new("bash");
    command.args(["-c", "read -r __"]).env("HOME", temp.path());
    let mut not_a_holder =
        park_and_wait_for_argv(command, None, &[b"bash", b"-c", b"read -r __"]);
    let ticks = crate::runtime::process_start_ticks;
    let (pid, successor_pid, outsider_pid, not_a_holder_pid) = (
        holder.pid(),
        successor.pid(),
        outsider.pid(),
        not_a_holder.pid(),
    );
    let (instance, successor_instance, outsider_instance, not_a_holder_instance) = (
        ticks(pid).unwrap(),
        ticks(successor_pid).unwrap(),
        ticks(outsider_pid).unwrap(),
        ticks(not_a_holder_pid).unwrap(),
    );

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        let record = temp.path().join(".omt").join("pty-holder.pid");
        std::fs::write(&record, pid.to_string()).unwrap();
        // The stand-ins are shells: make the shell one of this
        // installation's binaries, as the launcher slot.
        link_shell_at(
            &omt_common::paths::omtc_run_path(),
            temp.path(),
            &binary_of(pid),
        );

        // The role is judged on the command line AND the binary of the
        // process itself.
        assert_eq!(crate::runtime::holder_pid_identity(pid), Ours);
        assert_eq!(crate::runtime::holder_pid_identity(not_a_holder_pid), Foreign);

        // The tracked pty-holder of this installation pins.
        let pinned = crate::runtime::PinnedHolder::pin(pid, Some(instance))
            .expect("the tracked pty-holder of this installation pins");

        // Not without an instance snapshot — no evidence, no pin — nor
        // with one that is not this process's (a recycled pid).
        assert!(crate::runtime::PinnedHolder::pin(pid, None).is_none());
        assert!(crate::runtime::PinnedHolder::pin(pid, Some(instance.wrapping_add(1))).is_none());

        // Not the pty-holder of ANOTHER holder directory, though it has
        // the binary, the role and (here) the record.
        std::fs::write(&record, outsider_pid.to_string()).unwrap();
        assert!(crate::runtime::PinnedHolder::pin(outsider_pid, Some(outsider_instance)).is_none());

        // Not a process without the holder role, though the record
        // names it and it runs the installation's binary.
        std::fs::write(&record, not_a_holder_pid.to_string()).unwrap();
        assert!(
            crate::runtime::PinnedHolder::pin(not_a_holder_pid, Some(not_a_holder_instance)).is_none()
        );

        // Not once the record moved on to another holder.
        std::fs::write(&record, successor_pid.to_string()).unwrap();
        assert!(crate::runtime::PinnedHolder::pin(pid, Some(instance)).is_none());
        assert!(crate::runtime::PinnedHolder::pin(successor_pid, Some(successor_instance)).is_some());

        // The signal goes through the pin: it ends the pinned holder…
        assert!(
            matches!(
                pinned.terminate(std::time::Duration::from_secs(5)),
                crate::runtime::HolderExit::Exited
            ),
            "the pinned holder ended"
        );
        use std::os::unix::process::ExitStatusExt;
        let ended = holder.child.try_wait().unwrap();
        assert_eq!(
            ended.map(|status| status.signal()),
            Some(Some(libc::SIGKILL)),
            "the process that ended is the pinned one"
        );
        holder.reap();
        // …and nobody else.
        assert_eq!(successor.child.try_wait().unwrap(), None);
        assert_eq!(outsider.child.try_wait().unwrap(), None);
        assert_eq!(not_a_holder.child.try_wait().unwrap(), None);

        // Not a process that is gone.
        std::fs::write(&record, pid.to_string()).unwrap();
        assert!(crate::runtime::PinnedHolder::pin(pid, Some(instance)).is_none());
        assert_eq!(crate::runtime::holder_pid_identity(pid), Unknown, "nothing is left to read");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_image_is_recognised_by_what_it_is_not_by_its_name() {
    use crate::runtime::ExeIdentity::{Installation, Other, Unreadable};
    use crate::runtime::ImageName::{At, UnderAnotherName, Unlinked};
    use crate::runtime::{
        exe_evidence_of, exe_identity_from_evidence, ExeEvidence, FileId,
        InstallationBinary,
    };
    use std::ffi::OsStr;
    use std::path::PathBuf;

    let slot = PathBuf::from("/home/u/.omt/omtc-run");
    let now = FileId {
        device: 1,
        inode: 12,
    };
    let stranger = FileId {
        device: 1,
        inode: 11,
    };
    let installation = [
        InstallationBinary {
            path: Some(slot.clone()),
            file: SlotFile::There(now),
        },
        InstallationBinary {
            path: Some(PathBuf::from("/home/u/.omt/omtc")),
            file: SlotFile::Absent,
        },
    ];
    let named = OsStr::new;
    let image = |file, name| Some(ExeEvidence { file, name });
    use crate::runtime::SlotFile;

    // The evidence, from the reported path and the file's link count.
    assert_eq!(
        exe_evidence_of(named("/home/u/.omt/omtc-run"), 1, now),
        image(now, At(slot.clone()))
    );
    // A file that exists, but not under the reported name: a real file
    // whose name ends in the marker, or one kept alive under another
    // name after its own went away. Which of the two cannot be told —
    // the file decides.
    assert_eq!(
        exe_evidence_of(named("/opt/tool (deleted)"), 1, stranger),
        image(stranger, UnderAnotherName)
    );
    assert_eq!(
        exe_evidence_of(named("/home/u/.omt/omtc-run (deleted)"), 1, now),
        image(now, UnderAnotherName)
    );
    // Unlinked: the marker is the kernel's; the path the file had is
    // what is left.
    assert_eq!(
        exe_evidence_of(named("/home/u/.omt/omtc-run (deleted)"), 0, stranger),
        image(stranger, Unlinked(slot.clone()))
    );
    assert_eq!(
        exe_evidence_of(named("/home/u/.omt/omtc-run"), 0, stranger),
        None,
        "unlinked without the marker: nothing to go by"
    );

    // …and what it says about the installation.
    assert_eq!(exe_identity_from_evidence(None, &installation), Unreadable);
    assert_eq!(
        exe_identity_from_evidence(image(now, At(slot.clone())), &installation),
        Installation,
        "one of its files, under its name"
    );
    assert_eq!(
        exe_identity_from_evidence(
            image(now, At(PathBuf::from("/opt/moved-elsewhere"))),
            &installation
        ),
        Installation,
        "one of its files, wherever it is reported now: what it is decides"
    );
    assert_eq!(
        exe_identity_from_evidence(image(stranger, At(PathBuf::from("/opt/tool"))), &installation),
        Other,
        "a file that is none of the installation's, whatever it is called"
    );
    assert_eq!(
        exe_identity_from_evidence(
            image(stranger, At(PathBuf::from("/home/u/.omt/omtc-run (deleted)"))),
            &installation
        ),
        Other,
        "a real file NAMED like a deleted image of the slot is not the slot's"
    );
    assert_eq!(
        exe_identity_from_evidence(
            image(stranger, UnderAnotherName),
            &[InstallationBinary {
                path: Some(PathBuf::from("/opt/tool (deleted)")),
                file: SlotFile::There(stranger)
            }]
        ),
        Installation,
        "an installation file whose real name ends in the marker is still one"
    );
    // The caller's own image, kept alive under a name that went away: it
    // has no path left to compare — what it is says it all…
    assert_eq!(
        exe_identity_from_evidence(
            image(stranger, UnderAnotherName),
            &[InstallationBinary {
                path: None,
                file: SlotFile::There(stranger)
            }]
        ),
        Installation
    );
    // …and the name it is reported under is no path of the
    // installation's: it is a name the file no longer has.
    assert_eq!(
        exe_identity_from_evidence(
            image(stranger, UnderAnotherName),
            &[InstallationBinary {
                path: Some(PathBuf::from("/opt/origin")),
                file: SlotFile::Absent
            }]
        ),
        Other
    );

    // A path that could not be looked at has
    // not been ruled out. No match plus one such path is no verdict —
    // "verifiably another program's" needs every path accounted for…
    let unchecked = [
        InstallationBinary {
            path: Some(slot.clone()),
            file: SlotFile::There(now),
        },
        InstallationBinary {
            path: Some(PathBuf::from("/home/u/.omt/omtc")),
            file: SlotFile::Unverifiable(std::io::ErrorKind::PermissionDenied),
        },
    ];
    assert_eq!(
        exe_identity_from_evidence(image(stranger, At(PathBuf::from("/opt/tool"))), &unchecked),
        Unreadable,
        "the image may live at the path that could not be looked at"
    );
    assert_eq!(
        exe_identity_from_evidence(image(stranger, Unlinked(PathBuf::from("/opt/elsewhere"))), &unchecked),
        Unreadable
    );
    // …while any RELIABLE match still passes, whatever else is unchecked.
    assert_eq!(
        exe_identity_from_evidence(image(now, At(PathBuf::from("/opt/moved"))), &unchecked),
        Installation,
        "by what it is"
    );
    assert_eq!(exe_identity_from_evidence(None, &unchecked), Unreadable);
    // A linked image is NOT matched by its
    // name. Reported under a slot's path, but not the file that is at
    // the slot — by what it is it is a stranger, and the name adds
    // nothing…
    assert_eq!(
        exe_identity_from_evidence(image(stranger, At(slot.clone())), &installation),
        Other,
        "a linked image at a slot's path that holds ANOTHER file is not the slot's"
    );
    assert_eq!(
        exe_identity_from_evidence(image(stranger, At(slot.clone())), &unchecked),
        Unreadable,
        "…and one path that could not be looked at keeps it open, as for any stranger"
    );
    // …while an UNLINKED image is recognised by the path it had, where
    // the installation configured it…
    assert_eq!(
        exe_identity_from_evidence(image(stranger, Unlinked(slot.clone())), &unchecked),
        Installation,
        "the slot's path is the installation's own, whether or not it can be looked at now"
    );
    // The replaced-file upgrade: the holder ran from the slot, and the
    // file is unlinked since.
    assert_eq!(
        exe_identity_from_evidence(image(stranger, Unlinked(slot.clone())), &installation),
        Installation
    );
    assert_eq!(
        exe_identity_from_evidence(
            image(stranger, Unlinked(PathBuf::from("/opt/elsewhere"))),
            &installation
        ),
        Other
    );
    // An image that IS one of the installation's files is one though it
    // is unlinked — the caller's own replaced image, which the holder it
    // started runs too.
    assert_eq!(
        exe_identity_from_evidence(
            image(stranger, Unlinked(PathBuf::from("/opt/elsewhere"))),
            &[InstallationBinary {
                path: None,
                file: SlotFile::There(stranger)
            }]
        ),
        Installation
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_callers_own_image_is_what_it_runs_not_a_file_of_the_same_name() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let probe = fake_holder(temp.path());
    let shell = binary_of(probe.pid());
    drop(probe);

    let caller_exe = temp.path().join("caller").join("omtc");
    install_shell_at(&caller_exe, temp.path(), &shell);
    // The caller, and the holder it started from the very same file.
    let caller = fake_holder_from(&caller_exe, temp.path());
    let holder_of_old = fake_holder_from(&caller_exe, temp.path());
    // The upgrade: the file is replaced under both…
    install_shell_at(&caller_exe, temp.path(), &shell);
    // …and a file NAMED like the kernel's report of the old one is on
    // disk.
    let same_named = temp.path().join("caller").join("omtc (deleted)");
    install_shell_at(&same_named, temp.path(), &shell);
    let from_same_named = fake_holder_from(&same_named, temp.path());
    let from_new = fake_holder_from(&caller_exe, temp.path());
    let reported = |pid: u32| std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert_eq!(
        reported(caller.pid()),
        same_named,
        "precondition: the kernel reports the caller's image under the same-named file's path"
    );
    assert_eq!(reported(holder_of_old.pid()), same_named);

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        // What the caller sees of its installation: its own image.
        let installation =
            crate::runtime::installation_from(crate::runtime::PinnedImage::of_process(Some(caller.pid())));
        let identity = |pid: u32| {
            crate::runtime::exe_identity_from_evidence(
                crate::runtime::PinnedImage::of_process(Some(pid)).and_then(|image| image.evidence()),
                &installation,
            )
        };
        use crate::runtime::ExeIdentity::{Installation, Other};
        assert_eq!(
            identity(holder_of_old.pid()),
            Installation,
            "the holder runs the caller's own image, replaced or not"
        );
        // issue #16, codex round 6: NOT this installation's. The caller
        // runs the file that was at its path BEFORE the replacement;
        // the file there now is another one, and that the caller was
        // started from that path is all the two have in common.
        assert_eq!(
            identity(from_new.pid()),
            Other,
            "a holder started from the file now at the caller's (non-slot) path runs \
             another file than the caller"
        );
        assert_eq!(
            identity(from_same_named.pid()),
            Other,
            "a file merely NAMED like the report of the caller's image is not it"
        );
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_replaced_image_is_known_by_its_old_path_only_at_an_installation_slot() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let probe = fake_holder(temp.path());
    let shell = binary_of(probe.pid());
    drop(probe);

    let slot = temp.path().join(".omt").join("omtc-run");
    install_shell_at(&slot, temp.path(), &shell);
    let holder_of_old = fake_holder_from(&slot, temp.path());
    let elsewhere = temp.path().join("elsewhere").join("omtc");
    install_shell_at(&elsewhere, temp.path(), &shell);
    let stranger_of_old = fake_holder_from(&elsewhere, temp.path());
    // The upgrade: both files replaced underneath their processes…
    install_shell_at(&slot, temp.path(), &shell);
    install_shell_at(&elsewhere, temp.path(), &shell);
    let from_new = fake_holder_from(&slot, temp.path());
    let reported = |pid: u32| {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    for pid in [holder_of_old.pid(), stranger_of_old.pid()] {
        assert!(
            reported(pid).ends_with(" (deleted)"),
            "precondition: the file was replaced underneath pid {pid}"
        );
    }
    assert!(!reported(from_new.pid()).ends_with(" (deleted)"));

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        let installation = crate::runtime::installation_binaries();
        let identity = |pid: u32| {
            crate::runtime::exe_identity_from_evidence(
                crate::runtime::PinnedImage::of_process(Some(pid)).and_then(|image| image.evidence()),
                &installation,
            )
        };
        use crate::runtime::ExeIdentity::{Installation, Other};
        assert_eq!(
            crate::runtime::holder_pid_identity(holder_of_old.pid()),
            Ours,
            "the replaced slot file: known by the path it had, which the installation \
             configured"
        );
        assert_eq!(
            crate::runtime::holder_pid_identity(from_new.pid()),
            Ours,
            "the new slot file: known by what it is"
        );
        assert_eq!(
            crate::runtime::holder_pid_identity(stranger_of_old.pid()),
            Foreign,
            "replaced from a path that is no slot: not this installation's, whatever \
             file sits there now"
        );
        assert_eq!(identity(holder_of_old.pid()), Installation);
        assert_eq!(identity(from_new.pid()), Installation);
        assert_eq!(identity(stranger_of_old.pid()), Other);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_image_is_read_through_one_pinned_handle() {
    let source = crate::runtime::RUNTIME_SOURCE;
    let body = source
        .split("fn exe_identity_of(pid: u32)")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("exe_identity_of is in this file");
    // What it does, not what it says about it.
    let body: std::borrow::Cow<'_, str> = if body.contains("//") {
        std::borrow::Cow::Owned(
            body.lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    } else {
        std::borrow::Cow::Borrowed(body)
    };
    assert!(
        body.contains("PinnedImage::of_process(Some(pid))"),
        "the candidate's image is pinned first: {body}"
    );
    for two_looks in ["read_link", "metadata(", "current_exe"] {
        assert!(
            !body.contains(two_looks),
            "`exe_identity_of` takes no second look ({two_looks}): {body}"
        );
    }
    // The one place a process's image is opened does both readings
    // through the handle it opened.
    let pin = source
        .split("fn of_process(pid: Option<u32>)")
        .nth(1)
        .and_then(|rest| rest.split("\n    }\n").next())
        .expect("PinnedImage::of_process is in this file");
    assert!(pin.contains("libc::O_PATH"));
    assert!(
        pin.contains("image.metadata()") && pin.contains("/proc/self/fd/{}"),
        "link count and path are read from the handle: {pin}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_answerer_is_read_from_the_answering_connection() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let sock = crate::runtime::holder::holder_socket_path();
            assert_eq!(crate::runtime::answerer_of(&sock), Ok(None), "nothing listens");
            let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            serve_lists_forever(listener);
            let me = std::process::id();
            let started = crate::runtime::process_start_ticks(me).expect("a live process has a start");
            assert_eq!(
                crate::runtime::answerer_of(&sock),
                Ok(Some((me, started, crate::runtime::HolderProbe::Ready))),
                "the connection leads to THIS process, and it answered on it"
            );
            assert_eq!(crate::runtime::endpoint_is_held_by(me), Ok(()));

            let mut plain = std::process::Command::new("sleep").arg("60").spawn().unwrap();
            let refused = crate::runtime::endpoint_is_held_by(plain.id()).unwrap_err();
            assert!(
                refused.contains("answers the endpoint, not pid"),
                "whoever answers IS the endpoint's owner: {refused}"
            );
            plain.kill().unwrap();
            let _ = plain.wait();
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_connection_that_does_not_answer_the_protocol_is_no_identity() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [
            ("HOME", Some(temp.path().to_str().unwrap())),
            ("OMT_DIR", None),
        ],
        || {
            let sock = crate::runtime::holder::holder_socket_path();
            // A stale file: bound once, listener gone.
            drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
            let me = std::process::id();
            assert!(
                crate::runtime::endpoint_is_held_by(me)
                    .unwrap_err()
                    .contains("does not answer")
            );

            // A listener of THIS process that accepts and stays silent.
            std::fs::remove_file(&sock).unwrap();
            let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            let handle = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                std::thread::sleep(std::time::Duration::from_secs(1));
                drop(stream);
            });
            let refused = crate::runtime::endpoint_is_held_by(me).unwrap_err();
            assert!(
                refused.contains("did not answer the holder's protocol"),
                "accepted is not answered: {refused}"
            );
            handle.join().unwrap();
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn only_two_known_equal_instances_are_the_same_process() {
    use crate::runtime::InstanceComparison::{Different, Same, Unknown};
    use crate::runtime::compare_instances;
    assert_eq!(compare_instances(Some(7), Some(7)), Same);
    assert_eq!(compare_instances(Some(7), Some(8)), Different);
    assert_eq!(compare_instances(None, None), Unknown, "None == None proves nothing");
    assert_eq!(compare_instances(None, Some(7)), Unknown);
    assert_eq!(compare_instances(Some(7), None), Unknown);
}

#[cfg(target_os = "linux")]
#[test]
fn only_a_listening_socket_at_the_path_counts() {
    let table = "Num RefCount Protocol Flags Type St Inode Path\n\
                 0000: 00000002 00000000 00010000 0001 01 11111 /tmp/a.sock\n\
                 0000: 00000002 00000000 00000000 0001 01 22222 /tmp/a.sock\n\
                 0000: 00000002 00000000 00010000 0001 01 33333 /tmp/b.sock\n\
                 0000: 00000002 00000000 00010000 0002 01 44444 /tmp/a.sock\n\
                 0000: 00000002 00000000 00010000 0001 01 0 /tmp/a.sock\n";
    assert_eq!(crate::runtime::socket_inodes_from_table(table, "/tmp/a.sock"), vec![11111]);
    assert_eq!(
        crate::runtime::socket_inodes_from_table(table, "/tmp/c.sock"),
        Vec::<u64>::new()
    );
}

/// The number `pidfd_open` is asked for is a
/// `pid_t` — validated the way `kill(pid, 0)` validates its own (r4,
/// item 6). A `u32` outside that range is no process; a bare cast hands
/// the kernel the wrap-around instead.
#[cfg(target_os = "linux")]
#[test]
fn a_pin_is_opened_for_a_pid_t_not_the_bare_number() {
    let source = crate::runtime::RUNTIME_SOURCE;
    let body = source
        .split("fn pinned(snapshot: &ProcessSnapshot, role: Role) -> Result<Self, String> {")
        .nth(1)
        .and_then(|rest| rest.split("\n    }\n").next())
        .expect("RestartTarget::pinned is in this file");
    let ask = body.find("SYS_pidfd_open").expect("pin asks the kernel for a pidfd");
    assert!(
        body[..ask].contains("single_process_pid(snapshot.pid).ok_or_else"),
        "the number is validated as a pid_t before the kernel is asked: {body}"
    );
    assert!(
        body[ask..].starts_with("SYS_pidfd_open, number,"),
        "the kernel is asked for that validated number: {body}"
    );
    assert!(!body.contains("pid as libc::pid_t"), "no bare cast: {body}");
    // …and a number that is no pid_t pins nothing.
    assert!(crate::runtime::PinnedHolder::pin(u32::MAX, Some(0)).is_none());
    assert!(crate::runtime::PinnedHolder::pin(0, Some(0)).is_none());
}

#[test]
fn only_a_verified_holder_whose_record_says_old_gets_the_old_greeting() {
    use crate::runtime::holder_trust_from;
    use crate::runtime::HolderTrust::{ProveFirst, VerifiedLegacyHolder};
    use omt_common::version::HolderVersionClass::{Current, Legacy, Proves, TooOld, Unknown};
    let endpoint = std::net::SocketAddr::from(([127, 0, 0, 1], 5000));

    let old = VerifiedLegacyHolder {
        pid: 7,
        version: "1.9.11".to_string(),
        endpoint,
        instance: 42,
    };
    assert_eq!(
        holder_trust_from(Legacy, true, 7, "1.9.11", endpoint, 42),
        old,
        "record says old + identity verified: the old greeting, bound to that endpoint \\
         and that process instance"
    );
    assert_eq!(
        holder_trust_from(Legacy, false, 7, "1.9.11", endpoint, 42),
        ProveFirst,
        "record says old, identity NOT verified: refused"
    );
    assert_eq!(
        holder_trust_from(Current, true, 7, "1.10.0", endpoint, 42),
        ProveFirst,
        "a verified holder that is current proves like any other"
    );
    assert_eq!(
        holder_trust_from(TooOld, true, 7, "1.9.10", endpoint, 42),
        ProveFirst,
        "too old for this build to talk to"
    );
    assert_eq!(holder_trust_from(Current, false, 7, "1.10.0", endpoint, 42), ProveFirst);
    // A holder of the proving line proves (once
    // HOLDER is raised, that is what 1.10.0 becomes), and a record that
    // cannot be read vouches for nothing — both prove first.
    assert_eq!(
        holder_trust_from(Proves, true, 7, "1.10.0", endpoint, 42),
        ProveFirst,
        "a prover is never greeted the token-first way"
    );
    assert_eq!(holder_trust_from(Unknown, true, 7, "who knows", endpoint, 42), ProveFirst);
}

#[cfg(target_os = "linux")]
#[test]
fn without_an_endpoint_nothing_is_vouched_for() {
    use crate::runtime::holder_trust_for;
    use crate::runtime::HolderTrust::ProveFirst;
    let me = std::process::id();
    assert_eq!(holder_trust_for(Some(me), Some("1.9.11".into()), None), ProveFirst);
    assert_eq!(holder_trust_for(None, None, None), ProveFirst);
    // A pid with no process behind it: no instance, no trust.
    let endpoint = Some(std::net::SocketAddr::from(([127, 0, 0, 1], 5000)));
    assert_eq!(
        holder_trust_for(Some(u32::MAX), Some("1.9.11".into()), endpoint),
        ProveFirst,
        "no process instance behind the pid"
    );
    let production = crate::runtime::RUNTIME_SOURCE;
    assert!(
        !production.contains("TCP_TABLE_OWNER_PID_LISTENER"),
        "the LISTEN table says who has a socket on a port, not whose connection it is: no more"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_process_instance_is_the_creation_time() {
    use omtc_lib::uds_client::process_instance;
    let me = std::process::id();
    let a = process_instance(me).expect("this process has a creation time");
    assert_eq!(process_instance(me), Some(a), "…and it does not change");
    assert_eq!(a, crate::runtime::process_start_ticks(me).unwrap(), "the number holders are pinned by");
    assert_eq!(process_instance(u32::MAX), None);
}

#[cfg(target_os = "linux")]
#[test]
fn the_trust_follows_the_records_and_the_identity_of_the_process_they_name() {
    use crate::runtime::HolderTrust::{ProveFirst, VerifiedLegacyHolder};
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let probe = fake_holder(temp.path());
    let shell = binary_of(probe.pid());
    drop(probe);

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        let slot = omt_common::paths::omtc_run_path();
        install_shell_at(&slot, temp.path(), &shell);
        let ours = fake_holder_from(&slot, temp.path());
        // The role, but another program's binary: not this
        // installation's holder.
        let impostor = fake_holder(temp.path());
        let version_path = crate::runtime::holder::holder_version_path();
        let pid_path = crate::runtime::holder::holder_pid_path();

        // The endpoint the caller read once (`holder_trust_at` on
        // Windows); the trust is bound to it.
        let endpoint = std::net::SocketAddr::from(([127, 0, 0, 1], 5000));
        let trust = |pid: Option<u32>, version: Option<&str>| {
            crate::runtime::holder_trust_for(pid, version.map(str::to_string), Some(endpoint))
        };
        // On Unix there is no port record, so `holder_trust_at` has no
        // endpoint to bind anything to: always the proof.
        assert_eq!(
            crate::runtime::holder_trust_at(&omtc_lib::uds_client::HolderEndpoint::read("x").unwrap()),
            ProveFirst,
            "no endpoint record on Unix: nothing is vouched for"
        );

        // Old on record, and the record names our holder: vouched for.
        std::fs::write(&version_path, "1.9.11\n").unwrap();
        std::fs::write(&pid_path, ours.pid().to_string()).unwrap();
        assert_eq!(
            trust(Some(ours.pid()), Some("1.9.11")),
            VerifiedLegacyHolder {
                pid: ours.pid(),
                version: "1.9.11".to_string(),
                endpoint,
                instance: omtc_lib::uds_client::process_instance(ours.pid()).unwrap(),
            },
            "the version line is trimmed; the instance is the process's own"
        );

        // The record names a process that is not verifiably ours.
        std::fs::write(&pid_path, impostor.pid().to_string()).unwrap();
        assert_eq!(trust(Some(impostor.pid()), Some("1.9.11")), ProveFirst, "identity not verified");

        // A holder that is current on record proves, verified or not.
        std::fs::write(&pid_path, ours.pid().to_string()).unwrap();
        std::fs::write(&version_path, omt_common::version::HOLDER).unwrap();
        assert_eq!(trust(Some(ours.pid()), Some(omt_common::version::HOLDER)), ProveFirst, "current on record");

        // No version on record: nothing vouches.
        std::fs::remove_file(&version_path).unwrap();
        assert_eq!(trust(Some(ours.pid()), None), ProveFirst, "no version line");

        // A version this build cannot make sense of.
        std::fs::write(&version_path, "very old").unwrap();
        assert_eq!(trust(Some(ours.pid()), Some("very old")), ProveFirst, "not a version");

        // A record naming a process that is gone: no instance, no trust.
        let gone = fake_holder_from(&slot, temp.path());
        let gone_pid = gone.pid();
        drop(gone);
        std::fs::write(&version_path, "1.9.11").unwrap();
        std::fs::write(&pid_path, gone_pid.to_string()).unwrap();
        assert_eq!(trust(Some(gone_pid), Some("1.9.11")), ProveFirst, "the process is gone");

        // No record at all.
        std::fs::remove_file(&pid_path).unwrap();
        assert_eq!(trust(None, Some("1.9.11")), ProveFirst, "no pid record");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn an_old_holder_the_records_vouch_for_answers_the_probe() {
    use omtc_lib::uds_client::{ConnectionOwner, PeerFacts};
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;
    const OLD_TOKEN: &str = "old-holder-token";

    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    let probe = fake_holder(temp.path());
    let shell = binary_of(probe.pid());
    drop(probe);

    // The OLD holder: a loopback listener that takes the token first
    // and closes on anything else — what a pre-proof-round holder does
    // with an `auth_challenge`.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let old_holder = {
        let seen = seen.clone();
        std::thread::spawn(move || {
            // One connection per probe below.
            for stream in listener.incoming().take(5) {
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                let Ok(n) = reader.read_line(&mut first) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<omtc_lib::holder::HolderMessage>(&first)
                else {
                    continue;
                };
                seen.lock().unwrap().push(format!(
                    "{}:{}",
                    msg.msg_type,
                    msg.token.as_deref().unwrap_or("-")
                ));
                if msg.msg_type != "auth" || msg.token.as_deref() != Some(OLD_TOKEN) {
                    continue; // closes: the only answer it has
                }
                let mut list = String::new();
                if reader.read_line(&mut list).unwrap_or(0) == 0
                    || !list.contains("\"list\"")
                {
                    continue;
                }
                let _ = stream.write_all(b"{\"type\":\"list_result\",\"sessions\":[]}\n");
            }
        })
    };
    let port_path = temp.path().join(".omt").join("pty.port");
    std::fs::write(&port_path, format!("{port}\n{OLD_TOKEN}\n")).unwrap();

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        let slot = omt_common::paths::omtc_run_path();
        install_shell_at(&slot, temp.path(), &shell);
        let ours = fake_holder_from(&slot, temp.path());
        let impostor = fake_holder(temp.path());
        let version_path = crate::runtime::holder::holder_version_path();
        let pid_path = crate::runtime::holder::holder_pid_path();

        // What the system's table would say of the probe's connection
        // (`peer_facts_of_blocking` on Windows): owned by `owner`, the
        // process instance it has now.
        let table_says = |owner: u32| {
            move |stream: &std::net::TcpStream| {
                Some(PeerFacts {
                    endpoint: stream.peer_addr().ok()?,
                    owner: ConnectionOwner::One(owner),
                    instance_now: omtc_lib::uds_client::process_instance(owner),
                })
            }
        };
        let (ours_pid, impostor_pid) = (ours.pid(), impostor.pid());

        // Current on record: the proof is demanded, and this holder
        // cannot give it.
        std::fs::write(&version_path, omt_common::version::HOLDER).unwrap();
        std::fs::write(&pid_path, ours.pid().to_string()).unwrap();
        assert_eq!(
            crate::runtime::probe_port_file_with(&port_path, table_says(ours_pid)),
            crate::runtime::HolderProbe::NoAnswer,
            "a holder that is current on record is asked to prove"
        );

        // Old on record, and the record names our holder: the old
        // greeting — and it answers.
        std::fs::write(&version_path, "1.9.11").unwrap();
        assert_eq!(
            crate::runtime::probe_port_file_with(&port_path, table_says(ours_pid)),
            crate::runtime::HolderProbe::Ready,
            "the peer on the connection is the verified holder"
        );

        // Old on record, ours by the records —
        // but the connection's owner is somebody else (the holder went
        // away, the port was taken): proof is demanded, and the old
        // holder on this port cannot give it.
        assert_eq!(
            crate::runtime::probe_port_file_with(&port_path, table_says(impostor_pid)),
            crate::runtime::HolderProbe::NoAnswer,
            "the verified holder is not the peer on this connection"
        );

        // Old on record, but the process is not verifiably ours:
        // refused, whatever the table says of it.
        std::fs::write(&pid_path, impostor.pid().to_string()).unwrap();
        assert_eq!(
            crate::runtime::probe_port_file_with(&port_path, table_says(impostor_pid)),
            crate::runtime::HolderProbe::NoAnswer,
            "not for a process that merely claims the role"
        );

        // No version on record: nothing vouches.
        std::fs::remove_file(&version_path).unwrap();
        std::fs::write(&pid_path, ours.pid().to_string()).unwrap();
        assert_eq!(
            crate::runtime::probe_port_file_with(&port_path, table_says(ours_pid)),
            crate::runtime::HolderProbe::NoAnswer
        );
    });
    old_holder.join().unwrap();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        [
            "auth_challenge:-".to_string(),
            format!("auth:{OLD_TOKEN}"),
            "auth_challenge:-".to_string(),
            "auth_challenge:-".to_string(),
            "auth_challenge:-".to_string(),
        ],
        "only the vouched-for old holder, on its own connection, was greeted the old way"
    );
}

#[test]
fn the_probe_reads_the_peer_on_the_connected_socket_and_asks_the_one_rule() {
    let production = crate::runtime::RUNTIME_SOURCE;
    let probe = production
        .split("fn probe_port_stream_with(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("probe_port_stream_with is in this file");
    assert!(
        production
            .split("fn probe_port_file_with(")
            .nth(1)
            .is_some_and(|rest| rest.contains("probe_port_stream_with(stream, &record, peer_of)")),
        "the file probe connects, then hands the SAME stream to the handshake"
    );
    assert!(probe.contains("let mut reader = std::io::BufReader::new(&stream);"));
    assert!(probe.contains("let mut writer = &stream;"));
    let read = probe.find("let peer = peer_of(&stream);").expect("verify the same socket");
    let write = probe.find("legacy_auth_line(&record.token)").unwrap();
    assert!(read < write, "…before the token is written");
    assert_eq!(
        probe.matches("omtc_lib::uds_client::legacy_greeting_allowed(&trust, peer.as_ref())").count(),
        1,
        "the one rule, as the client library asks it: {probe}"
    );
    assert!(
        production.contains("probe_port_file_with(port_path, omtc_lib::uds_client::peer_facts_of_blocking)"),
        "the production probe takes the peer from the system's table"
    );
    assert_eq!(
        production.matches("fn probe_port_file_with(").count(),
        1
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_that_merely_calls_itself_pty_holder_is_not_ours() {
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    // No launcher slot here: whatever runs is another program.
    let impostor = fake_holder(temp.path());
    let (pid, instance) = (impostor.pid(), crate::runtime::process_start_ticks(impostor.pid()).unwrap());

    crate::runtime::with_test_home(temp.path().to_str().unwrap(), || {
        let record = temp.path().join(".omt").join("pty-holder.pid");
        std::fs::write(&record, pid.to_string()).unwrap();
        assert_eq!(
            crate::runtime::holder_pid_identity(pid),
            Foreign,
            "the command line claims the role; the binary is another program"
        );
        assert!(
            crate::runtime::PinnedHolder::pin(pid, Some(instance)).is_none(),
            "nothing may be pinned to a process that only claims the role"
        );
        assert!(ParkedChild::proc_stat(pid).is_some(), "and it was left alone");

        // The installation's own binary, but with more on the command
        // line than the transport ever starts a holder with.
        link_shell_at(&omt_common::paths::omtc_run_path(), temp.path(), &binary_of(pid));
        let script_dir = stand_in_script();
        let mut command = std::process::Command::new("bash");
        command
            .args(["-c", "exec -a omtc bash pty-holder extra"])
            .current_dir(script_dir.path())
            .env("HOME", temp.path());
        let chatty = ParkedChild::spawn_with_script_dir(command, Some(script_dir));
        let chatty_pid = chatty.pid();
        // Settles however long the scheduler takes for the second exec
        // (see `a_stand_in_is_waited_for_however_long_its_exec_takes`).
        chatty.wait_for_argv(&[b"omtc", b"pty-holder", b"extra"]).unwrap();
        assert_eq!(
            crate::runtime::holder_pid_identity(chatty_pid),
            Foreign,
            "the holder command line is exactly one argument long"
        );
        std::fs::write(&record, chatty_pid.to_string()).unwrap();
        assert!(
            crate::runtime::PinnedHolder::pin(
                chatty_pid,
                Some(crate::runtime::process_start_ticks(chatty_pid).unwrap())
            )
            .is_none(),
            "nothing may be pinned to a process with a longer command line"
        );
    });
}
