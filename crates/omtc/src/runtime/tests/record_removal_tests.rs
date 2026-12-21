use super::put_back_without_replacing as put_back;
use super::remove_record_if_it_names as remove;
use super::PutBack::{Restored, TheirsAgain};
use super::RecordRemoval::Removed;

fn entries(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn an_unparseable_residue_is_claimed_before_it_is_removed() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("terminal.pid");
    let zero = std::time::Duration::ZERO;

    std::fs::write(&record, "not a pid").unwrap();
    let before = super::RecordFileSnapshot::of(&record).unwrap();
    assert_eq!(
        super::remove_unparseable_residue(&record, &before, zero),
        Removed
    );
    assert!(!record.exists(), "the old residue is gone");
    assert_eq!(entries(&dir), Vec::<String>::new(), "no claim is left over");

    // The claimed file became a valid registration while it was being
    // claimed: it is put back, complete.
    std::fs::write(&record, "4242\n").unwrap();
    let before = super::RecordFileSnapshot::of(&record).unwrap();
    let outcome = super::remove_unparseable_residue(&record, &before, zero);
    assert!(
        matches!(
            outcome,
            super::RecordRemoval::ChangedHands(super::PutBack::Restored)
        ),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "4242\n");
    assert_eq!(entries(&dir), vec!["terminal.pid".to_string()]);

    // The file the age was judged on was replaced before the claim: the
    // claimed copy is not the judged one — put back and stop.
    std::fs::write(&record, "not a pid").unwrap();
    let judged = super::RecordFileSnapshot::of(&record).unwrap();
    std::fs::write(dir.join("replacement"), "another writer").unwrap();
    std::fs::rename(dir.join("replacement"), &record).unwrap();
    let outcome = super::remove_unparseable_residue(&record, &judged, zero);
    assert!(
        matches!(
            outcome,
            super::RecordRemoval::ChangedHands(super::PutBack::Restored)
        ),
        "{outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "another writer",
        "the file that replaced the judged one is put back, not deleted"
    );
    assert_eq!(entries(&dir), vec!["terminal.pid".to_string()]);

    // Same file, but FRESH: a writer that rewrote it is still inside its
    // write. It is put back and the registration backs off.
    std::fs::write(&record, "not a pid").unwrap();
    let fresh = super::RecordFileSnapshot::of(&record).unwrap();
    let outcome =
        super::remove_unparseable_residue(&record, &fresh, std::time::Duration::from_secs(3600));
    assert!(
        matches!(outcome, super::RecordRemoval::StillBeingWritten(_)),
        "{outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "not a pid",
        "the fresh half-write is put back"
    );
    assert_eq!(entries(&dir), vec!["terminal.pid".to_string()]);
}

#[test]
fn a_claimed_residue_that_cannot_be_inspected_is_not_read_as_gone() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("terminal.pid");
    std::fs::write(&record, "not a pid").unwrap();
    let before = super::RecordFileSnapshot::of(&record).unwrap();
    let outcome = super::remove_unparseable_residue_with(
        &record,
        &before,
        std::time::Duration::ZERO,
        |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
    );
    match outcome {
        super::RecordRemoval::Unreadable(why) => {
            assert!(why.contains("could not be inspected"), "{why}");
            assert!(why.contains("put back: Restored"), "{why}");
        }
        other => panic!("an uninspectable claim is not \"already gone\": {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "not a pid",
        "the residue is back at its public path"
    );
    assert_eq!(entries(&dir), vec!["terminal.pid".to_string()], "no claim is left over");

    // A confirmed NotFound is the one clean "it is gone". Make the
    // injection stand for a REAL disappearance: the claimed entry is
    // removed before the reader answers, so no claim is left behind
    // (r16 review: the old injected case left the real claim in the
    // directory).
    let claim = std::cell::RefCell::new(None);
    let outcome = super::remove_unparseable_residue_with(
        &record,
        &before,
        std::time::Duration::ZERO,
        |path| {
            *claim.borrow_mut() = Some(path.to_path_buf());
            std::fs::remove_file(path).unwrap();
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        },
    );
    assert_eq!(outcome, super::RecordRemoval::AlreadyGone);
    let claim = claim.into_inner().expect("the claim was seen");
    assert!(!claim.exists(), "a confirmed NotFound leaves no claim behind");
}

#[cfg(unix)]
#[test]
fn a_linked_residue_is_not_read_as_gone_and_is_put_back() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("terminal.pid");
    let target = dir.join("no-such-target");
    std::os::unix::fs::symlink(&target, &record).unwrap();

    // The entry is there; following it finds nothing — the two
    // answers the old `metadata` folded together.
    assert!(
        std::fs::symlink_metadata(&record).is_ok(),
        "the link is a directory entry"
    );
    assert!(
        std::fs::metadata(&record).is_err(),
        "following the link finds no target"
    );
    let before = super::RecordFileSnapshot::of(&record)
        .expect("lstat sees the dangling link as an entry");
    assert!(before.is_symlink, "the entry itself is a link");

    let outcome =
        super::remove_unparseable_residue(&record, &before, std::time::Duration::ZERO);
    match outcome {
        super::RecordRemoval::Unreadable(why) => {
            assert!(why.contains("symbolic link"), "{why}");
            assert!(why.contains("put back"), "{why}");
        }
        other => panic!("a link is not removable residue: {other:?}"),
    }
    assert_eq!(
        std::fs::read_link(&record).unwrap(),
        target,
        "the link is back at the public path, unchanged"
    );
    assert_eq!(
        entries(&dir),
        vec!["terminal.pid".to_string()],
        "no claim is left over"
    );
}

#[cfg(unix)]
#[test]
fn a_linked_residue_whose_public_name_was_taken_keeps_its_claim() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("terminal.pid");
    let target = dir.join("no-such-target");
    std::os::unix::fs::symlink(&target, &record).unwrap();
    let before = super::RecordFileSnapshot::of(&record).unwrap();
    let claim_seen = std::cell::RefCell::new(None);

    // The claim happens, and before the claimed entry is inspected a
    // successor takes the public name.
    let outcome = super::remove_unparseable_residue_with(
        &record,
        &before,
        std::time::Duration::ZERO,
        |claimed| {
            *claim_seen.borrow_mut() = Some(claimed.to_path_buf());
            std::fs::write(&record, "successor").unwrap();
            super::RecordFileSnapshot::of(claimed)
        },
    );
    match outcome {
        super::RecordRemoval::Unreadable(why) => {
            assert!(why.contains("symbolic link"), "{why}");
            assert!(why.contains("taken again by a successor"), "{why}");
            assert!(why.contains("kept at"), "{why}");
        }
        other => panic!("a linked residue is not removable: {other:?}"),
    }
    let claim = claim_seen.into_inner().expect("the claim was seen");
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "successor",
        "the successor's file at the public name is untouched"
    );
    assert_eq!(
        std::fs::read_link(&claim).unwrap(),
        target,
        "the claimed link is kept under its private name"
    );
    let mut names = entries(&dir);
    names.sort();
    let mut expected = vec!["terminal.pid".to_string(), claim.file_name().unwrap().to_string_lossy().into_owned()];
    expected.sort();
    assert_eq!(names, expected, "both directory entries survive");

    // issue #16, r18 review (finding 6): a LATER normal claim of the
    // same public record uses a freshly generated private name, so it
    // does not overwrite the object deliberately kept above.
    std::fs::write(&record, "4242\n").unwrap();
    assert_eq!(remove(&record, 4242), super::RecordRemoval::Removed);
    assert_eq!(
        std::fs::read_link(&claim).unwrap(),
        target,
        "the retained claim survived a later normal claim of the same record"
    );
}

#[test]
fn a_record_is_removed_only_while_it_names_the_process_that_ended() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("pty-holder.pid");

    // Nothing there: it was already gone (issue #16, codex round 12,
    // finding 6 — the old code reported NotNamed here, and the rename
    // window reported a put-back failure for a file never claimed).
    assert_eq!(remove(&record, 4242), super::RecordRemoval::AlreadyGone);
    assert_eq!(entries(&dir), Vec::<String>::new(), "no claim file for a record that never was");

    // The record names the process that was ended: it goes — with
    // whitespace, as the holder writes it.
    std::fs::write(&record, "4242\n").unwrap();
    assert_eq!(remove(&record, 4242), Removed, "a record naming the ended process is removed");
    assert!(!record.exists());
    assert_eq!(entries(&dir), Vec::<String>::new(), "and no claim file is left behind");

    // The record names ANOTHER process — one that registered while the
    // restart waited: it is not this restart's, and it stays exactly as
    // it was.
    std::fs::write(&record, "7\n").unwrap();
    assert_eq!(remove(&record, 4242), super::RecordRemoval::NotNamed, "a record naming another process is not removed");
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "7\n", "left as it was");
    assert_eq!(entries(&dir), vec!["pty-holder.pid".to_string()], "nothing else appears in the directory");

    // A record that cannot be read as a pid says nothing about who
    // owns it: it stays too.
    std::fs::write(&record, "not a pid").unwrap();
    assert_eq!(remove(&record, 4242), super::RecordRemoval::NotNamed);
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "not a pid");

    // A private entry left by an earlier, interrupted removal is NOT
    // reused: the new claim picks a fresh name, so the old entry is
    // left untouched.
    let stale_claim = dir.join(format!("pty-holder.pid.replaced-by-{}", std::process::id()));
    std::fs::write(&stale_claim, "999999\n").unwrap();
    std::fs::write(&record, "4242\n").unwrap();
    assert_eq!(remove(&record, 4242), Removed);
    assert!(!record.exists(), "{:?}", entries(&dir));
    assert_eq!(
        std::fs::read_to_string(&stale_claim).unwrap(),
        "999999\n",
        "the old private entry is not overwritten by the new claim"
    );
    std::fs::remove_file(&stale_claim).unwrap();

    // The transport's record is removed the same way.
    let transport = dir.join("terminal.pid");
    std::fs::write(&transport, "4242\n").unwrap();
    assert_eq!(remove(&transport, 4242), Removed);
    assert!(!transport.exists());
    assert!(entries(&dir).is_empty(), "the directory holds neither record nor claim: {:?}", entries(&dir));

    // …and it goes through the CLAIM: the record is
    // renamed first, read AGAIN under the claim's name, and only that is
    // deleted — never "read, then unlink by path". Round 8 pinned that
    // in the source text; what it protects is read off the directory
    // now, by the two tests below.
}

#[test]
fn an_unreadable_record_or_a_failed_claim_is_said_apart_from_gone() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("pty-holder.pid");

    // A directory where the record should be: read fails with EISDIR,
    // which is not NotFound.
    std::fs::create_dir(&record).unwrap();
    match remove(&record, 4242) {
        super::RecordRemoval::Unreadable(why) => {
            assert!(why.contains("cannot be read"), "{why}")
        }
        other => panic!("an unreadable record is not gone: {other:?}"),
    }
    assert!(record.is_dir(), "and nothing was claimed or removed");

    // A record naming the ended process in a directory this process may
    // not write: the claim's rename fails, and the failure names the
    // CLAIM — the record is still at its path.
    std::fs::remove_dir(&record).unwrap();
    std::fs::write(&record, "4242\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // PREMISE: this manufactures
        // PermissionDenied with a read-only directory. A process that
        // can write it anyway (root, or CAP_DAC_OVERRIDE) does not get
        // the error, so the premise is checked and the assertion is
        // skipped when it does not hold — instead of failing for a
        // reason the test never had.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let premise_holds = std::fs::write(dir.join("writability-probe"), b"x").is_err();
        if premise_holds {
            let outcome = remove(&record, 4242);
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                matches!(outcome, super::RecordRemoval::ClaimFailed(ref error) if error.kind() == std::io::ErrorKind::PermissionDenied),
                "{outcome:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&record).unwrap(),
                "4242\n",
                "the record was never claimed, and is still where it was"
            );
        } else {
            // Recorded, not silently "passed": without this premise the
            // branch above proves nothing.
            let _ = std::fs::remove_file(dir.join("writability-probe"));
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            eprintln!(
                "note: this process can write a 0555 directory (root or \
                 CAP_DAC_OVERRIDE); the PermissionDenied claim check was skipped"
            );
        }
    }
}

#[test]
fn a_put_back_replaces_nothing_at_the_record_s_path() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("pty-holder.pid");
    let claim = dir.join("pty-holder.pid.replaced-by-7");
    let read = |file: &std::path::Path| std::fs::read_to_string(file).unwrap();

    // Theirs again: a record written to the path while the restart waited.
    std::fs::write(&path, "5000\n").unwrap();
    std::fs::write(&claim, "4242\n").unwrap();
    assert_eq!(put_back(&claim, &path), TheirsAgain);
    assert_eq!(read(&path), "5000\n", "what is there now is left as it is");
    assert!(!claim.exists(), "the out-of-date claim is gone");
    std::fs::remove_file(&path).unwrap();
    #[cfg(unix)]
    {
        // A dangling symbolic link is something at the path, not a free name.
        std::os::unix::fs::symlink(dir.join("gone"), &path).unwrap();
        std::fs::write(&claim, "4242\n").unwrap();
        assert!(!path.exists(), "what the link names is not there");
        assert_eq!(put_back(&claim, &path), TheirsAgain);
        assert!(
            std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink(),
            "the link is still the link it was"
        );
        assert_eq!(std::fs::read_link(&path).unwrap(), dir.join("gone"));
        assert!(!claim.exists(), "{:?}", entries(&dir));
        std::fs::remove_file(&path).unwrap();
    }

    // A directory.
    std::fs::write(&claim, "4242\n").unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(put_back(&claim, &path), TheirsAgain);
    assert!(path.is_dir());
    assert!(!claim.exists(), "{:?}", entries(&dir));
    std::fs::remove_dir(&path).unwrap();

    // Free again: the claim is the record, whole, and nothing else is left.
    std::fs::write(&claim, "4242\n").unwrap();
    assert_eq!(put_back(&claim, &path), Restored);

    assert_eq!(read(&path), "4242\n");
    assert_eq!(entries(&dir), vec!["pty-holder.pid".to_string()]);
}

/// The pure half: what the result of the move says. A name that is
/// taken says TheirsAgain; anything else is a failure that keeps the
/// claim — never read as "free".
#[test]
fn what_a_put_back_attempt_says() {
    use super::PutBack::{self, Failed};
    use std::io::ErrorKind;
    assert_eq!(PutBack::judged(Ok(())), Restored);
    assert_eq!(
        PutBack::judged(Err(std::io::Error::from(ErrorKind::AlreadyExists))),
        TheirsAgain
    );
    for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound, ErrorKind::Other] {
        assert_eq!(
            PutBack::judged(Err(std::io::Error::from(kind))),
            Failed(std::io::Error::from(kind)),
            "{kind:?} is not a free path: the error is kept, to say why"
        );
    }
}

/// The holder in a process of its own: it registers — writes its own pid into the record through its
/// name, as a holder does, and confirms that by reading the name back —
/// again and again, and in between keeps an eye on the record, which
/// must keep being its own. Run with `OMT_TEST_RECORD` set by
/// `a_restart_and_a_holder_on_one_record_leave_it_the_holder_s`;
/// without it there is nothing to do.
#[cfg(target_os = "linux")]
#[test]
fn record_writer_helper() {
    let (Ok(record), Ok(stop)) = (
        std::env::var("OMT_TEST_RECORD"),
        std::env::var("OMT_TEST_STOP"),
    ) else {
        return;
    };
    let record = std::path::PathBuf::from(record);
    let stop = std::path::PathBuf::from(stop);
    let mine = format!("{}\n", std::process::id());
    let mut taken_over = false;
    'rounds: while !stop.exists() {
        // Register: the record is written through its name, as a holder
        // writes it, and confirmed by reading the name back. A write
        // that landed in a claim the restart was removing left nothing
        // at the name: register again.
        let mut confirmed = false;
        for _ in 0..200 {
            std::fs::write(&record, &mine).unwrap();
            if std::fs::read_to_string(&record).is_ok_and(|text| text == mine) {
                confirmed = true;
                break;
            }
            if stop.exists() {
                break 'rounds;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(confirmed, "the record never took this holder's pid");
        // "Serving": the record stays this holder's — or is gone for a
        // moment, while the restart holds it as a claim and puts it
        // back. Another process's pid in its place is what the restart's
        // second read of the claim is there to prevent.
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            match std::fs::read_to_string(&record) {
                Ok(text) if text == mine => {}
                Err(_) => {}
                Ok(text) => {
                    eprintln!("[writer] the record says {text:?}, not {mine:?}");
                    taken_over = true;
                }
            }
        }
    }
    std::fs::write(&record, &mine).unwrap();
    std::process::exit(i32::from(taken_over));
}

#[cfg(target_os = "linux")]
#[test]
fn a_restart_and_a_holder_on_one_record_leave_it_the_holder_s() {
    use std::io::Read as _;
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().join(".omt");
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("pty-holder.pid");
    let stop = temp.path().join("stop");
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "runtime::record_removal_tests::record_writer_helper",
            "--nocapture",
        ])
        .env_clear()
        .env("OMT_TEST_RECORD", &record)
        .env("OMT_TEST_STOP", &stop)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut writer = command.spawn().expect("the holder, in a process of its own");
    let holder = writer.id();
    let drain = |pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut pipe = pipe;
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let said = [
        drain(Box::new(writer.stdout.take().unwrap())),
        drain(Box::new(writer.stderr.take().unwrap())),
    ];

    // The restart: the ended process's record (only ever written onto a
    // free name — what its end left), then the removal — again and again.
    let ended = 4242;
    let staged = dir.join("ended.pid.staged");
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut rounds = 0usize;
    while std::time::Instant::now() < deadline {
        // Written whole first, then linked onto the free name: it appears
        // complete or not at all, and never onto the holder's record.
        std::fs::write(&staged, format!("{ended}\n")).unwrap();
        match std::fs::hard_link(&staged, &record) {
            Ok(()) => {}
            // Taken already (by the holder's record): nothing to leave.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("leaving the ended process's record: {error}"),
        }
        let _ = std::fs::remove_file(&staged);
        let _ = remove(&record, ended);
        rounds += 1;
    }
    std::fs::write(&stop, "stop").unwrap();
    let status = loop {
        match writer.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(error) => panic!("waiting for the holder: {error}"),
        }
    };
    let said: Vec<String> = said
        .into_iter()
        .map(|thread| String::from_utf8_lossy(&thread.join().unwrap()).into_owned())
        .collect();
    assert!(
        status.success(),
        "the holder read another process's pid in its record ({status}; {rounds} rounds):\n{}",
        said.join("\n")
    );
    assert!(
        rounds >= 200,
        "the two hardly met ({rounds} rounds in 1.5 s): {}",
        said.join("\n")
    );
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        format!("{holder}\n"),
        "the record left behind is the holder's"
    );
    assert_eq!(
        entries(&dir),
        vec!["pty-holder.pid".to_string()],
        "no claim is left over"
    );
}
