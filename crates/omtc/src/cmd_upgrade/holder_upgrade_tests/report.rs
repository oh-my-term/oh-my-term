use super::*;

/// A pipe that answers each read from a script of its own.
struct Scripted<F: FnMut(&mut [u8]) -> std::io::Result<usize>>(F);

impl<F: FnMut(&mut [u8]) -> std::io::Result<usize>> std::io::Read for Scripted<F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (self.0)(buf)
    }
}

#[test]
fn what_is_read_of_a_child_is_bounded_as_it_arrives() {
    use crate::cmd_upgrade::{read_into, Keep, PipeTail};
    const LIMIT: usize = 16;
    let mut head = PipeTail::default();
    head.push(b"0123456789", Keep::Head(LIMIT));
    head.push(b"abcdef", Keep::Head(LIMIT));
    assert_eq!(head.kept, b"0123456789abcdef", "up to the bound, everything is kept");
    assert!(!head.over && !head.finished(), "an open pipe within the bound");
    head.push(b"x", Keep::Head(LIMIT));
    assert!(head.over, "the bound plus ONE byte is too much");
    assert_eq!(head.kept.len(), LIMIT, "…and that byte is not kept");
    head.push(&[b'x'; 8192], Keep::Head(LIMIT));
    assert_eq!(head.kept.len(), LIMIT, "however much more comes, nothing more is accumulated");
    assert_eq!(head.total, LIMIT as u64 + 1 + 8192, "it is counted, not kept");

    let mut tail = PipeTail::default();
    let log = b"first line\nsecond line\nlast line\n";
    tail.push(log, Keep::Tail(LIMIT));
    tail.push(b"one more\n", Keep::Tail(LIMIT));
    assert_eq!(tail.kept.len(), LIMIT, "the last bytes, and only they");
    assert!(tail.over, "more than the bound came");
    assert!(
        tail.kept.ends_with(b"one more\n"),
        "the END of the output is what is kept: {:?}",
        String::from_utf8_lossy(&tail.kept)
    );

    // A read that fails ends the pipe and says so.
    let mut last = PipeTail::default();
    read_into(
        Scripted(|_| Err::<usize, _>(std::io::Error::other("the pipe broke"))),
        Keep::Head(LIMIT),
        false,
        |tail| last = tail.clone(),
    );
    assert!(last.finished(), "a pipe that cannot be read is not waited for");
    assert_eq!(last.failed.as_deref(), Some("the pipe broke"));
    assert!(!last.eof, "…and it is no EOF either");

    // Some data, then a failure: the data is kept, the failure said.
    let mut reads = 0;
    read_into(
        Scripted(|buf: &mut [u8]| {
            reads += 1;
            match reads {
                1 => {
                    buf[..5].copy_from_slice(b"early");
                    Ok(5)
                }
                _ => Err(std::io::Error::other("the pipe broke")),
            }
        }),
        Keep::Head(LIMIT),
        false,
        |tail| last = tail.clone(),
    );
    assert_eq!(last.kept, b"early");
    assert_eq!(last.failed.as_deref(), Some("the pipe broke"));

    // Interrupted by a signal: resumed, not a failure — here to EOF.
    let mut reads = 0;
    read_into(
        Scripted(|_: &mut [u8]| {
            reads += 1;
            match reads {
                1 => Err(std::io::Error::from(std::io::ErrorKind::Interrupted)),
                _ => Ok(0),
            }
        }),
        Keep::Head(LIMIT),
        false,
        |tail| last = tail.clone(),
    );
    assert!(last.eof && last.failed.is_none(), "{last:?}");
}

#[test]
fn a_last_failure_line_without_a_newline_is_settled_at_eof() {
    use crate::cmd_upgrade::{Keep, read_into};
    let mut last = None;
    read_into(
        std::io::Cursor::new(b"takeover failed: no newline".to_vec()),
        Keep::Tail(1024),
        true,
        |tail| last = Some(tail.clone()),
    );
    let tail = last.expect("the reader publishes its tail");
    assert!(tail.eof);
    assert_eq!(
        tail.failure_seen.as_deref(),
        Some("takeover failed: no newline"),
        "the final line is a line at EOF"
    );
    // A read FAILURE settles nothing: its last line was never finished.
    let mut reads = 0;
    let mut last = None;
    read_into(
        Scripted(move |buf: &mut [u8]| {
            reads += 1;
            if reads == 1 {
                buf[..10].copy_from_slice(b"takeover f");
                Ok(10)
            } else {
                Err(std::io::Error::other("the pipe broke"))
            }
        }),
        Keep::Tail(1024),
        true,
        |tail| last = Some(tail.clone()),
    );
    let tail = last.expect("the reader publishes its tail");
    assert!(!tail.eof && tail.failed.is_some(), "{tail:?}");
    assert_eq!(tail.failure_seen, None, "a broken read proves nothing about its last line");

    // issue #16, codex round 11 (finding 8): ONE trailing CR is the line
    // ending, however the line ends. The same bytes before a LF and at
    // EOF must be judged alike — the EOF path used to remove a CR and
    // then hand the result to `failure_line`, which removes another.
    use crate::cmd_upgrade::PipeTail;
    for (crs, expected) in [
        (0, Some("takeover failed")),
        (1, Some("takeover failed")),
        (2, None),
    ] {
        let line = format!("takeover failed{}", "\r".repeat(crs));
        let lf_chunk = format!("{line}\n");
        let mut lf = PipeTail::default();
        lf.push(lf_chunk.as_bytes(), Keep::Tail(1024));
        lf.note_failure(lf_chunk.as_bytes());
        assert_eq!(
            lf.failure_seen.as_deref(),
            expected,
            "{crs} CR(s) before a LF"
        );

        let mut eof = PipeTail::default();
        eof.push(line.as_bytes(), Keep::Tail(1024));
        eof.note_failure(line.as_bytes());
        eof.eof = true;
        eof.settle_last_line();
        assert_eq!(
            eof.failure_seen.as_deref(),
            expected,
            "{crs} CR(s) at EOF — the same bytes are the same line"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_query_whose_output_stays_open_after_the_child_exited_is_abandoned_at_the_deadline() {
    let mock = INSTALLED_MOCK.clone();
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    let run = tempfile::tempdir().unwrap();
    let holds = run.path().join("holds-the-output");
    let started = std::time::Instant::now();
    let answer = temp_env::with_var("MOCK_HOLD_PIPE", Some(holds.to_str().unwrap()), || {
        crate::cmd_upgrade::ask_installed_binary_within(
            &mock,
            Some("1.9.11"),
            false,
            std::time::Duration::from_secs(1),
        )
    });
    let waited = started.elapsed();
    let holder: u32 = std::fs::read_to_string(&holds)
        .expect("the stand-in names the process that holds its output")
        .trim()
        .parse()
        .unwrap();
    let alive = crate::runtime::is_process_running(holder);
    // Not the query's child (a grandchild of this test): the query
    // could not reach it, and did not. The test owns it, and ends it —
    // which also ends the reader thread that was left to the pipe.
    unsafe {
        libc::kill(holder as i32, libc::SIGKILL);
        let mut status = 0;
        libc::waitpid(holder as i32, &mut status, 0);
    }
    assert!(alive, "the descendant holding the output was left alone");
    assert!(
        waited >= std::time::Duration::from_millis(900) && waited < std::time::Duration::from_secs(10),
        "the query comes back at its deadline, whatever holds the output: {waited:?}"
    );
    let err = answer.expect_err("no whole answer within the deadline is no answer");
    for part in ["it exited with", "output was still open", "1s", "query was abandoned"] {
        assert!(err.contains(part), "{part:?} is missing from: {err}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_takeover_that_outlives_the_wait_is_left_running_and_said_unconfirmed() {
    use crate::cmd_upgrade::TransportMove;
    let mock = INSTALLED_MOCK.clone();
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    let run = tempfile::tempdir().unwrap();
    let pid_file = run.path().join("supervisor.pid");
    let verdict = temp_env::with_vars(
        [
            ("MOCK_TAKEOVER_SLEEP", Some("30")),
            ("MOCK_TAKEOVER_PIDFILE", Some(pid_file.to_str().unwrap())),
        ],
        || crate::cmd_upgrade::move_transport_within(&mock, &["takeover"], std::time::Duration::from_secs(1)),
    );
    let supervisor: u32 = std::fs::read_to_string(&pid_file)
        .expect("the stand-in supervisor names itself")
        .trim()
        .parse()
        .unwrap();
    let alive = crate::runtime::is_process_running(supervisor);
    // It is this test's child: ended and reaped here.
    unsafe {
        libc::kill(supervisor as i32, libc::SIGKILL);
        let mut status = 0;
        libc::waitpid(supervisor as i32, &mut status, 0);
    }
    assert!(alive, "the supervisor was not ended by the upgrader");
    let why = match verdict {
        TransportMove::Unconfirmed(why) => why,
        other => panic!("a move nobody confirmed is not {other:?}"),
    };
    for part in [
        &format!("the supervisor (pid {supervisor})"),
        "was still running",
        "left running",
        "the worker it started",
        "whether it did is not known here",
    ] {
        assert!(why.contains(part), "{part:?} is missing from: {why}");
    }

    let pid_file = run.path().join("descendant.pid");
    // A supervisor that exits while a process IT started holds the
    // output: what had arrived is the verdict, the rest is not waited
    // for.
    let verdict = temp_env::with_vars(
        [
            ("MOCK_TAKEOVER_OUT", Some("takeover complete")),
            ("MOCK_HOLD_PIPE", Some(pid_file.to_str().unwrap())),
        ],
        || crate::cmd_upgrade::move_transport_within(&mock, &["takeover", "--keep-holder"], std::time::Duration::from_secs(1)),
    );
    // Not this test's child (a grandchild, since reparented): ended by
    // pid, reaped by init.
    let holder: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    unsafe {
        libc::kill(holder as i32, libc::SIGKILL);
    }
    // issue #16, codex round 9 (P2, finding 9): READY arrived, but over
    // a stdout still open — the rest of the supervisor's words were not
    // waited for, so "moved" is not this upgrade's to say. (The test
    // used to require the wrong result here.)
    let why = match verdict {
        TransportMove::Unconfirmed(why) => why,
        other => panic!("an answer still arriving is not a whole one: {other:?}"),
    };
    assert!(
        why.contains("takeover complete") && why.contains("stdout was still open"),
        "{why}"
    );
}

#[test]
fn the_transport_is_said_by_its_result_not_by_the_plan() {
    use crate::cmd_upgrade::TransportMove;
    // Both streams read to their end, as a finished supervisor's are
    // (the round-9 evidence: end of stream, failure line, last line).
    let tail = |bytes: &[u8]| {
        let mut tail = crate::cmd_upgrade::PipeTail::default();
        tail.push(bytes, crate::cmd_upgrade::Keep::Tail(crate::cmd_upgrade::TAKEOVER_KEEP));
        tail.note_failure(bytes);
        tail.eof = true;
        // What the reader does at EOF (issue #16, codex round 10,
        // finding 10): the last line is settled even without a newline.
        tail.settle_last_line();
        tail
    };
    let v = |out: &str, err: &str, ok: bool| {
        crate::cmd_upgrade::takeover_verdict(&tail(out.as_bytes()), &tail(err.as_bytes()), ok)
    };
    assert_eq!(v("takeover complete\n", "", true), TransportMove::Moved);
    assert_eq!(
        v(
            "takeover parked: the server denied this agent as inactive\n",
            "",
            true
        ),
        TransportMove::Parked
    );
    assert!(
        matches!(
            v("takeover still in progress; detaching\n", "", true),
            TransportMove::Unconfirmed(_)
        ),
        "started but not done: unconfirmed, not moved"
    );
    assert!(
        matches!(
            v("", "takeover failed: the server said no\n", false),
            TransportMove::Failed(reason) if reason.contains("the server said no")
        ),
        "the supervisor's reason is carried"
    );
    assert!(matches!(v("", "", true), TransportMove::Unconfirmed(_)));
    assert!(matches!(v("", "", false), TransportMove::Failed(_)));

    // issue #16, codex round 8 (P2): "moved" needs all three — the
    // exact word as the LAST line, exit 0, no failure reported. Any
    // line containing the words used to do, read before the exit code
    // and the stderr were.
    assert_eq!(
        v("warning: this and that\ntakeover complete\n", "", true),
        TransportMove::Moved,
        "log lines before the verdict are fine"
    );
    assert_eq!(v("takeover complete\r\n", "", true), TransportMove::Moved, "a Windows line ending");
    // The line syntax is defined: ONE trailing `\r` is the ending, and
    // nothing else is trimmed (issue #16, codex round 10, finding 10).
    assert_eq!(v("takeover complete\r", "", true), TransportMove::Moved, "a final CR ends the last line too");
    for (out, why_not) in [
        ("takeover complete \n", "a trailing blank is part of the line"),
        ("takeover complete\t\n", "a trailing tab is part of the line"),
        (" takeover complete\n", "a leading blank is part of the line"),
    ] {
        let verdict = v(out, "", true);
        assert!(
            matches!(verdict, TransportMove::Unconfirmed(_)),
            "{why_not:?} is no READY: {verdict:?}"
        );
    }
    // EOF settles the last line: the supervisor's final failure line
    // needs no newline.
    let out = tail(b"");
    let err = tail(b"takeover failed: the last words");
    assert_eq!(
        err.failure_seen.as_deref(),
        Some("takeover failed: the last words"),
        "the final stderr line is settled at EOF"
    );
    assert!(matches!(
        crate::cmd_upgrade::takeover_verdict(&out, &err, false),
        TransportMove::Failed(reason) if reason.contains("the last words")
    ));
    // …and leading whitespace is not the supervisor's words: a line
    // merely carrying the text is no failure report.
    let err = tail(b" takeover failed: not the supervisor's line");
    assert_eq!(err.failure_seen, None, "the words must BEGIN the line");
    // A tail that overflowed MID-LINE: its first fragment is no line.
    // The fragment here reads exactly like the success line, which is
    // why it must not be read as one.
    let mut truncated = crate::cmd_upgrade::PipeTail::default();
    truncated.push(
        b"0123456789takeover complete",
        crate::cmd_upgrade::Keep::Tail("takeover complete".len()),
    );
    truncated.eof = true;
    assert!(truncated.kept_starts_mid_line, "10 bytes were dropped mid-line");
    assert_eq!(crate::cmd_upgrade::terminal_line(&truncated), None, "a fragment is no line");
    assert!(
        matches!(
            crate::cmd_upgrade::takeover_verdict(&truncated, &tail(b""), true),
            TransportMove::Unconfirmed(_)
        ),
        "a truncated last line is not READY"
    );
    // The same drop at a newline boundary keeps the line whole.
    let mut whole = crate::cmd_upgrade::PipeTail::default();
    whole.push(
        b"0123456789\nhello\ntakeover complete",
        crate::cmd_upgrade::Keep::Tail("takeover complete".len()),
    );
    whole.eof = true;
    assert!(!whole.kept_starts_mid_line, "the drop was on a newline");
    assert_eq!(
        crate::cmd_upgrade::terminal_line(&whole).as_deref(),
        Some("takeover complete"),
        "a whole line is a line"
    );
    for (out, err, ok, why_not) in [
        ("takeover complete\nsomething after\n", "", true, "not the last line"),
        ("the supervisor said takeover complete\n", "", true, "a longer line that contains the words"),
        ("takeover complete\n", "", false, "the success word with a failing exit"),
        ("takeover complete\n", "takeover failed: the server said no\n", true, "the success word next to a reported failure"),
        ("takeover parked: reason\n", "", false, "the parked word with a failing exit"),
    ] {
        let verdict = v(out, err, ok);
        assert!(
            matches!(verdict, TransportMove::Unconfirmed(_)),
            "{why_not:?} is no READY, and no clean failure either: {verdict:?}"
        );
    }
    assert!(
        matches!(
            v("takeover complete\n", "takeover failed: the worker said no\n", false),
            TransportMove::Failed(reason) if reason.contains("takeover failed: the worker said no")
                && reason.contains("takeover complete")
        ),
        "the supervisor's failure with its failing exit is the verdict, the success word noted"
    );
    assert!(
        !matches!(
            v("", "the worker printed: takeover failed: not mine\n", false),
            TransportMove::Failed(reason) if reason.contains("takeover failed")
        ),
        "a mention of the words inside a longer stderr line is not the supervisor's report"
    );

    // issue #16, codex round 9 (P2, finding 9): the success line is the
    // WHOLE line, and a success over a stream still open is no evidence
    // of what the supervisor finished saying.
    for (out, err, ok, why_not) in [
        ("takeover complete: extra\n", "", true, "the success word with details it never writes"),
        ("takeover complete; extra\n", "", true, "the same with a semicolon"),
        ("takeover complete.\n", "", true, "a sentence with the words in it"),
    ] {
        let verdict = v(out, err, ok);
        assert!(
            matches!(verdict, TransportMove::Unconfirmed(_)),
            "{why_not:?} is no READY: {verdict:?}"
        );
    }
    let mut open = crate::cmd_upgrade::PipeTail::default();
    open.push(b"takeover complete\n", crate::cmd_upgrade::Keep::Tail(crate::cmd_upgrade::TAKEOVER_KEEP));
    assert!(
        matches!(
            crate::cmd_upgrade::takeover_verdict(&open, &tail(b""), true),
            TransportMove::Unconfirmed(why) if why.contains("stdout was still open")
        ),
        "an answer still arriving is not a whole one"
    );
    // …and a failure seen earlier is kept even when later output pushes
    // it out of the kept tail.
    let mut err_tail = crate::cmd_upgrade::PipeTail::default();
    err_tail.push(b"takeover failed: the worker said no\n", crate::cmd_upgrade::Keep::Tail(1024));
    err_tail.note_failure(b"takeover failed: the worker said no\n");
    err_tail.push(&vec![b'x'; 64 * 1024], crate::cmd_upgrade::Keep::Tail(1024));
    err_tail.note_failure(&vec![b'x'; 64 * 1024]);
    err_tail.eof = true;
    assert!(
        !String::from_utf8_lossy(&err_tail.kept).contains("takeover failed"),
        "the bytes are gone from the tail itself"
    );
    assert!(
        matches!(
            crate::cmd_upgrade::takeover_verdict(&tail(b"takeover complete\n"), &err_tail, true),
            TransportMove::Unconfirmed(why) if why.contains("takeover failed: the worker said no")
        ),
        "the failure is still the evidence: the supervisor said it and exited 0"
    );

    // The parent says the result; the plan says only the holder
    // decision.
    let production = UPGRADE_SOURCE;
    assert_eq!(
        production.matches("the transport was moved to the new omtc").count(),
        1,
        "said once, and only by the READY arm"
    );
    let body = production
        .split("fn carry_out_plan(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("carry_out_plan is in this file");
    assert!(
        body.contains("move_transport(exec_path, args)") && body.contains("TransportMove::Moved"),
        "the takeover is waited for and its verdict reported: {body}"
    );
    assert!(
        body.contains("no transport was running"),
        "absence is said too: {body}"
    );
    assert!(
        !body.contains("takeover started (pid"),
        "fire-and-forget wording is gone: {body}"
    );
    // issue #16, codex round 8, P2: a takeover that failed, parked or
    // went unconfirmed says what was OBSERVED. Not receiving READY
    // says nothing about the transport that was running — it is not
    // declared to be still on the old omtc (or declared anything).
    // (The body as its strings read: line continuations joined.)
    let flat = body.replace('\\', "").split_whitespace().collect::<Vec<_>>().join(" ");
    for unobserved in [
        "the transport still runs the previous omtc",
        "the transport may still run the previous omtc",
        "so the transport stays as it was",
    ] {
        assert!(!flat.contains(unobserved), "{unobserved:?} is not this upgrade's to say: {flat}");
    }
    assert_eq!(
        flat.matches("was not checked here").count(),
        4,
        "parked, unconfirmed and failed each say what they did not check: {flat}"
    );
    for part in [
        "the supervisor said the server denied this agent as inactive",
        "this upgrade started no takeover for it",
        "no transport was running when the upgrade looked",
    ] {
        assert!(flat.contains(part), "{part:?} is missing from: {flat}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_installed_omtc_s_words_come_labelled_and_after_this_upgrade_s_own() {
    let knob = |key: &'static str, value: String| (key, value);
    const OLD_WORDS: &str = "old words: the transport was moved to the new omtc";
    const THEIRS: &str = "the installed omtc's own words";

    // A holder and a transport, both kept (no `--restart-holder`): the
    // installed stand-in says `keep` and, in its notice, that the
    // transport was moved; its takeover supervisor stand-in then
    // reports READY for real.
    let mut scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let holder = scene.stand_in(&home, "pty-holder", "read -r __");
    let transport = scene.stand_in(&home.join("scripts"), "start", "read -r __");
    scene.install_records(holder, "1.9.11");
    std::fs::write(home.join(".omt").join("terminal.pid"), format!("{transport}\n"))
        .unwrap();
    scene.restart_with(
        "notice-after-ready",
        &[
            knob("MOCK_NOTICE", OLD_WORDS.into()),
            knob("MOCK_TAKEOVER_OUT", "takeover complete".into()),
        ],
        false,
    );
    scene.expect(0, &[]);
    let own = scene
        .output
        .find("[self-update] the transport was moved to the new omtc.")
        .expect("this upgrade's own conclusion, from the supervisor's READY");
    let theirs = scene.output.find(THEIRS).expect("the notice, labelled");
    assert!(own < theirs, "the other build's words come AFTER this upgrade's:\n{}", scene.output);
    let labelled = scene
        .output
        .lines()
        .find(|line| line.contains(THEIRS))
        .unwrap();
    assert!(labelled.contains(OLD_WORDS), "the notice itself is in the labelled line: {labelled}");
    assert_eq!(
        scene.output.matches("the transport was moved to the new omtc").count(),
        2,
        "said once by this upgrade, once — labelled — in the other build's words:\n{}",
        scene.output
    );
    drop(scene);

    // The takeover FAILS while the installed omtc's notice says
    // "moved": this upgrade reports the supervisor's failure and what
    // it did not check — never that the old transport is still running.
    let mut scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let holder = scene.stand_in(&home, "pty-holder", "read -r __");
    let transport = scene.stand_in(&home.join("scripts"), "start", "read -r __");
    scene.install_records(holder, "1.9.11");
    std::fs::write(home.join(".omt").join("terminal.pid"), format!("{transport}\n"))
        .unwrap();
    scene.restart_with(
        "notice-after-failure",
        &[
            knob("MOCK_NOTICE", OLD_WORDS.into()),
            knob("MOCK_TAKEOVER_ERR", "takeover failed: the server said no".into()),
            knob("MOCK_TAKEOVER_EXIT", "1".into()),
        ],
        false,
    );
    scene.expect(
        0,
        &[
            "the takeover did not complete (takeover failed: the server said no)",
            "was not checked here",
            "what this upgrade did to the transport is said above, not here",
        ],
    );
    for unobserved in [
        "the transport still runs the previous omtc",
        "the transport may still run the previous omtc",
        "so the transport stays as it was",
    ] {
        assert!(
            !scene.output.contains(unobserved),
            "{unobserved:?} was not observed:\n{}",
            scene.output
        );
    }
    let own = scene.output.find("the takeover did not complete").unwrap();
    let theirs = scene.output.find(THEIRS).unwrap();
    assert!(own < theirs, "this upgrade's failure first, the other build's words after:\n{}", scene.output);
    drop(scene);

    // The installed omtc cannot be asked: the notice is THIS upgrader's
    // explanation — said as it is, and never labelled as the installed
    // omtc's.
    let mut scene = Scene::new();
    let home = scene.home.path().to_path_buf();
    let holder = scene.stand_in(&home, "pty-holder", "read -r __");
    let transport = scene.stand_in(&home.join("scripts"), "start", "read -r __");
    scene.install_records(holder, "1.9.11");
    std::fs::write(home.join(".omt").join("terminal.pid"), format!("{transport}\n"))
        .unwrap();
    scene.restart_with("notice-from-upgrader", &[knob("MOCK_FAIL", "1".into())], false);
    scene.expect(
        0,
        &[
            "[self-update] could not ask the installed omtc",
            "this upgrade started no takeover for it",
        ],
    );
    assert!(
        !scene.output.contains(THEIRS),
        "the upgrader's own words are not the installed omtc's:\n{}",
        scene.output
    );
    drop(scene);
}
