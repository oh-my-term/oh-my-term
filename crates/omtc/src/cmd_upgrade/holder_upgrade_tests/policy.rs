use super::*;

#[test]
fn windows_swap_only_rolls_back_a_successful_move() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("omtc.exe");
    let staged = dir.path().join("omtc.tmp.12.0");
    let mut calls = 0;
    let err = crate::cmd_upgrade::windows_swap_aside(&exe, &staged, |_, _| {
        calls += 1;
        Err(std::io::Error::from_raw_os_error(17))
    }).unwrap_err();
    assert_eq!(calls, 1);
    assert!(err.contains("running executable") && err.contains("17"));
    std::fs::write(&exe, "previous").unwrap();
    let err = crate::cmd_upgrade::windows_swap_aside(&exe, &staged, |a, b| std::fs::rename(a, b)).unwrap_err();
    assert!(err.contains("restored"));
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "previous");
    let mut calls = 0;
    let err = crate::cmd_upgrade::windows_swap_aside(&exe, &staged, |_, _| {
        calls += 1;
        if calls == 1 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(17)) }
    }).unwrap_err();
    assert!(err.contains("rollback failed") && err.contains("omtc.old.exe"));
}

#[test]
fn windows_swap_handles_busy_backup_and_temporary_sharing_violation() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("omtc.exe");
    let staged = dir.path().join("omtc.tmp.12.0");
    std::fs::create_dir(exe.with_extension("old.exe")).unwrap();
    std::fs::write(&exe, "previous").unwrap();
    std::fs::write(&staged, "new").unwrap();
    let mut busy = true;
    let backup = crate::cmd_upgrade::windows_swap_aside(&exe, &staged, |a, b| {
        if a == staged && busy {
            busy = false;
            return Err(std::io::Error::from_raw_os_error(32));
        }
        std::fs::rename(a, b)
    }).unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    assert_eq!(std::fs::read_to_string(backup).unwrap(), "previous");
    assert!(exe.with_extension("old.exe").is_dir());
}

#[test]
fn an_older_holder_is_kept_unless_the_user_asked_for_a_restart() {
    assert_eq!(decide_holder_upgrade(None, false), Nothing, "no holder running");
    assert_eq!(decide_holder_upgrade(None, true), Nothing);
    assert_eq!(
        decide_holder_upgrade(Some(Some(omt_common::version::HOLDER)), false),
        Nothing,
        "current: nothing to say"
    );
    assert_eq!(
        decide_holder_upgrade(Some(Some(omt_common::version::HOLDER)), true),
        Nothing,
        "and nothing to restart"
    );
    assert_eq!(
        decide_holder_upgrade(Some(Some(" 1.9.11\n")), false),
        KeepAndLeaveTransport,
        "a PTY-only holder must keep the old transport too"
    );
    assert_eq!(
        decide_holder_upgrade(Some(Some("1.9.11")), true),
        Restart,
        "…unless the user asked"
    );
    assert_eq!(
        decide_holder_upgrade(Some(Some("1.9.10")), false),
        KeepAndLeaveTransport,
        "too old for this build: kept all the same, and its old transport stays with it"
    );
    assert_eq!(decide_holder_upgrade(Some(Some("1.9.10")), true), Restart);
    assert_eq!(
        decide_holder_upgrade(Some(None), false),
        KeepAndLeaveTransport,
        "a holder that recorded nothing readable"
    );
    assert_eq!(decide_holder_upgrade(Some(Some("who knows")), false), KeepAndLeaveTransport);
}

#[test]
fn the_notice_says_the_holder_stayed_and_how_to_restart_it() {
    use omt_common::version::HolderVersionClass::{Current, Legacy, Proves, TooOld, Unknown};
    use crate::cmd_upgrade::holder_left_running_notice as notice;
    let words = |class, recorded| notice(class, recorded, "1.10.0").expect("a notice");
    for part in [
        "HOLDER 1.9.11",
        "HOLDER 1.10.0",
        "left running",
        "sessions stay",
        "predates holder-side IPC authentication",
        "omtc restart",
    ] {
        assert!(words(Legacy, Some("1.9.11")).contains(part), "{part:?} is missing from: {}", words(Legacy, Some("1.9.11")));
    }
    assert!(
        !words(Legacy, Some("1.9.11")).to_lowercase().contains("lost"),
        "nothing is lost by default"
    );
    // issue #16, codex round 6: the sessions being kept means the
    // holder-side fixes are NOT in yet — say so, and what the restart
    // costs. issue #16, codex round 7 (P2): the plan says nothing about
    // the transport — "moved" is the PARENT's to say, by its RESULT.
    for class in [Legacy, Proves] {
        let kept = words(class, Some("1.9.11"));
        for part in [
            "The current sessions are kept",
            "security fixes included",
            "takes effect only after `omtc restart`",
            "restart ends the sessions still open",
        ] {
            assert!(kept.contains(part), "{class:?}: {part:?} is missing from: {kept}");
        }
        assert!(
            !kept.contains("moved") && !kept.contains("the transport"),
            "{class:?}: the plan claims no transport move: {kept}"
        );
    }
    // A holder of the proving line, older than this build: kept the same
    // way — but it does prove its identity, so nothing says it does not.
    let proves = words(Proves, Some("1.10.0"));
    assert!(proves.contains("left running") && proves.contains("omtc restart"), "{proves}");
    assert!(!proves.contains("predates"), "{proves}");
    assert_eq!(
        crate::cmd_upgrade::holder_left_running_notice(Current, Some("1.10.0"), "1.10.0"),
        None,
        "a current holder is not announced as left running"
    );

    // issue #16, codex round 6 (P2): KNOWN below the floor is the one
    // case that is told it cannot be connected to — on Windows only.
    // issue #16, codex round 7 (P2): the transport is not promised to
    // exist (the parent says what actually runs).
    let too_old = words(TooOld, Some("1.9.10"));
    let unknown = words(Unknown, None);
    for note in [&too_old, &unknown] {
        assert!(
            !note.contains("transport") && !note.contains("moved to the new omtc"),
            "no transport claims in the plan: {note}"
        );
    }
    for part in [
        "HOLDER 1.9.10",
        &format!("supports holders back to HOLDER {}", omt_common::version::HOLDER_COMPATIBLE_SINCE),
        "on Windows",
        "cannot connect to this one",
        "omtc restart",
    ] {
        assert!(too_old.contains(part), "{part:?} is missing from: {too_old}");
    }
    // issue #16: on Unix a holder of any age is connected to without a
    // handshake, so the notice must not promise failure everywhere.
    assert!(
        !too_old.contains("commands will fail") && !too_old.contains("cannot work"),
        "only Windows cannot connect: {too_old}"
    );

    // A holder whose version cannot be read is not known to be too old:
    // Windows asks it to prove its identity; only a holder that cannot
    // is out of reach. No "cannot connect to this one" here — and no
    // AGE is inferred (issue #16, codex round 7, P2): "cannot prove"
    // used to be worded as "older than the floor".
    for (recorded, shown) in [(None, "<unknown>"), (Some(""), "<unknown>"), (Some("who knows"), "who knows")] {
        let unknown = words(Unknown, recorded);
        for part in [
            &format!("no version this omtc can read ({shown})"),
            "HOLDER 1.10.0",
            "left running",
            "ask the holder to prove its identity",
            "cannot prove",
            "on Windows",
            "omtc restart",
        ] {
            assert!(unknown.contains(part), "{recorded:?}: {part:?} is missing from: {unknown}");
        }
        assert!(
            !unknown.contains("cannot connect to this one")
                && !unknown.contains("supports holders back to")
                && !unknown.contains("older than"),
            "{recorded:?}: not a known-too-old holder, and no age inferred: {unknown}"
        );
    }
}

#[test]
fn the_class_of_a_holder_that_recorded_nothing_is_not_too_old() {
    use omt_common::version::HolderVersionClass::{Current, Legacy, TooOld, Unknown};
    assert_eq!(crate::cmd_upgrade::holder_class(None), Unknown);
    assert_eq!(crate::cmd_upgrade::holder_class(Some("")), Unknown);
    assert_eq!(crate::cmd_upgrade::holder_class(Some("1.10")), Unknown, "not X.Y.Z");
    assert_eq!(crate::cmd_upgrade::holder_class(Some("who knows")), Unknown);
    assert_eq!(crate::cmd_upgrade::holder_class(Some("1.9.10")), TooOld);
    assert_eq!(crate::cmd_upgrade::holder_class(Some("1.9.11")), Legacy);
    assert_eq!(crate::cmd_upgrade::holder_class(Some(omt_common::version::HOLDER)), Current);
}

#[test]
fn nothing_ends_or_asks_about_the_holder_unless_asked() {
    let production = UPGRADE_SOURCE;
    assert!(
        !production.contains("Restart pty-holder now?"),
        "the upgrade does not prompt about the holder"
    );
    let body = production
        .split("fn restart_from_snapshots(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("restart_from_snapshots is in this file");
    assert!(
        body.contains("holder_upgrade_plan_sourced(") && body.contains("restart_holder,"),
        "the decision is asked of the installed binary, with the flag: {body}"
    );
    // issue #16, codex round 8 (P2): the installed omtc's notice is
    // another build's words. It is said AFTER this upgrade's own
    // conclusions, and labelled as whose it is; only the upgrader's
    // own explanation (the installed binary could not be asked) is
    // said as it is, where it always was — first.
    assert!(
        body.contains(concat!(
            "if source == PlanSource::Upgrader && let Some(notice) = &plan.notice {\n",
            "        eprintln!(\"{notice}\");"
        )),
        "the upgrader's own notice is said first, as it is: {body}"
    );
    let own = body.find("carry_out_plan(").expect("this upgrade's own step");
    let theirs = body
        .find("if source == PlanSource::InstalledBinary && let Some(notice) = &plan.notice")
        .expect("the installed omtc's notice, in its place");
    assert!(own < theirs, "the other build's words come after this upgrade's: {body}");
    assert!(
        body.contains("the installed omtc's own words"),
        "and labelled as whose they are: {body}"
    );
    assert_eq!(
        body.matches("eprintln!(\"{notice}\")").count(),
        1,
        "said raw once — the upgrader's own — and never the installed omtc's: {body}"
    );
    // issue #16, codex round 6 (P1): never by the upgrader's own
    // constants — those are the OLD build's compatibility range.
    assert!(
        !body.contains("decide_holder_upgrade("),
        "the upgrade body does not classify the recorded version itself: {body}"
    );
    assert!(!body.contains("auto_yes"), "`--yes` is not consulted about the holder: {body}");
    // issue #16, codex round 7 (P1): no bare-number kills — the restart
    // ends only PINNED targets, and only after the snapshots re-check.
    assert_eq!(
        production.matches("kill_process(").count(),
        0,
        "no bare-number kill in the upgrade: every signal goes through a pinned target"
    );
    let restart_body = production
        .split("fn restart_the_holder(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("restart_the_holder is in this file");
    assert_eq!(
        restart_body.matches("pin_or_leave(").count(),
        3,
        "the holder, the transport AND the launcher's worker are pinned before anything \
         is ended (issue #16, codex round 10, finding 6): {restart_body}"
    );
    assert!(
        !restart_body.contains("RestartTarget::pinned("),
        "the pins happen in one place, before the first end: {restart_body}"
    );
    let pin_body = production
        .split("fn pin_or_leave(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("pin_or_leave is in this file");
    assert!(
        pin_body.contains("RestartTarget::pinned(") && pin_body.contains("nothing was ended"),
        "a pin that cannot be had ends nothing and says so: {pin_body}"
    );
    // The launcher's worker: pinned with the rest, never whatever the
    // record names later; deduplicated by INSTANCE (round 10, finding
    // 6), and the record's answer no longer dropped.
    let worker_body = production
        .split("fn end_slot_worker(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("end_slot_worker is in this file");
    assert!(
        !worker_body.contains("RestartTarget::pinned("),
        "the worker's pin came with the others, before any end: {worker_body}"
    );
    for pinned_as in ["same_process_instance", "clean_worker_record"] {
        assert!(worker_body.contains(pinned_as), "{pinned_as:?} is missing: {worker_body}");
    }
    assert_eq!(
        production.matches("restart_the_holder(").count(),
        2,
        "its definition and ONE caller, the upgrade's Restart arm"
    );
}

#[test]
fn every_takeover_the_upgrade_starts_keeps_the_holder() {
    use crate::cmd_upgrade::HolderUpgradeDecision::{Keep, KeepAndLeaveTransport, Nothing, Restart};
    use crate::cmd_upgrade::PostSwapStep::{Restart as RestartStep, Takeover};
    use crate::cmd_upgrade::{post_swap_step, takeover_arguments as args, HolderUpgradePlan};
    let plan = |decision| HolderUpgradePlan {
        decision,
        target_holder: "1.10.0".to_string(),
        notice: None,
    };
    // No `--restart-holder` anywhere in this part: nothing gets
    // restarted (the flag is the next test's).
    let step = |decision| post_swap_step(&plan(decision), false).0;
    let keep = Some(&["takeover", crate::cmd_takeover::KEEP_HOLDER_FLAG][..]);
    assert_eq!(step(Keep), Takeover);
    assert_eq!(args(step(Keep)), keep, "the upgrade promised the sessions stay: so does the takeover");
    // issue #16, codex round 7 (P1): a holder the installed binary
    // judged CURRENT — and (round 9) one whose record says nothing at
    // all: "nothing to decide" is no licence to end it.
    assert_eq!(step(Nothing), Takeover);
    assert_eq!(args(step(Nothing)), keep, "the takeover keeps the holder, recorded or not");
    assert_eq!(args(step(KeepAndLeaveTransport)), None, "the old transport stays with its holder");
    // A restart asked for by the user restarts in place: no takeover —
    // the restart starts what is needed itself.
    assert_eq!(
        post_swap_step(&plan(Restart), true).0,
        RestartStep,
        "both were restarted in place"
    );
    assert_eq!(args(post_swap_step(&plan(Restart), true).0), None);

    // …and the upgrade starts it with exactly those arguments: the
    // spawn takes what the step says, spelled out nowhere else.
    let production = UPGRADE_SOURCE;
    let spawn = production
        .split("fn carry_out_plan(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("carry_out_plan is in this file");
    assert!(
        spawn.contains("move_transport(exec_path, args)")
            && spawn.contains("takeover_arguments(step)"),
        "the takeover's arguments come from the step the upgrader may take, and its \
         verdict is waited for: {spawn}"
    );
    assert!(
        !spawn.contains("\"takeover\""),
        "the upgrade body spells no takeover arguments of its own: {spawn}"
    );
    // issue #16, codex round 9 (P1): there is no "ordinary" takeover
    // left for the upgrade to start — the step carries no such choice.
    let step = production
        .split("enum PostSwapStep {")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("PostSwapStep is in this file");
    assert!(
        !step.contains("keep_holder"),
        "whether the holder is kept is not a choice the step makes any more: {step}"
    );
    assert!(
        !production.contains("&[\"takeover\"][..]") && !production.contains("Some(&[\"takeover\"])"),
        "nowhere does the upgrade start a takeover without the flag: {production}"
    );
}

#[test]
fn a_restart_the_installed_binary_wants_is_carried_out_only_when_the_user_asked() {
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    use crate::cmd_upgrade::PostSwapStep::{LeaveAsIs, Restart as RestartStep};
    use crate::cmd_upgrade::{post_swap_step, takeover_arguments};
    let mock = INSTALLED_MOCK.clone();
    for flag in [false, true] {
        let plan = temp_env::with_vars(
            [
                ("MOCK_TARGET", Some("9.9.9")),
                ("MOCK_FLOOR", Some("1.9.11")),
                ("MOCK_ALWAYS_RESTART", Some("1")),
            ],
            || crate::cmd_upgrade::holder_upgrade_plan_of(&mock, true, Some(omt_common::version::HOLDER), flag),
        );
        assert_eq!(plan.decision, Restart, "--restart-holder={flag}: the stand-in says restart");
        let (step, note) = post_swap_step(&plan, flag);
        assert_eq!(
            takeover_arguments(step),
            None,
            "--restart-holder={flag}: neither starts a takeover"
        );
        if flag {
            assert_eq!(step, RestartStep, "--restart-holder={flag}: asked for, carried out");
            assert_eq!(note, None, "--restart-holder={flag}: nothing to explain");
            continue;
        }
        assert_eq!(
            step,
            LeaveAsIs,
            "--restart-holder={flag}: not asked for, not carried out"
        );
        let note = note.expect("--restart-holder=false: the user is told why nothing happened");
        for part in [
            "wants the running pty-holder restarted",
            &format!("the installed omtc (HOLDER {}) ", plan.target_holder),
            "--restart-holder was not given",
            "NOT restarted",
            "ending the sessions in it is your call",
            "Nothing was changed",
            "`omtc upgrade --restart-holder`",
            "`omtc restart`",
            "ends the sessions open at the time",
        ] {
            assert!(
                note.contains(part),
                "--restart-holder={flag}: {part:?} is missing from: {note}"
            );
        }
    }

    // …and the execution goes through it, with the flag: nothing acts
    // on the plan's decision alone.
    let production = UPGRADE_SOURCE;
    let body = production
        .split("fn carry_out_plan(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .unwrap();
    assert!(
        body.contains("post_swap_step(plan, restart_holder)"),
        "the step is decided with the flag — and with nothing it could read off the holder: {body}"
    );
    assert!(
        !body.contains("plan.decision == HolderUpgradeDecision::Restart"),
        "the plan's decision alone never restarts anything: {body}"
    );
    assert!(body.contains("if step == PostSwapStep::Restart"), "the step does: {body}");
    assert_eq!(
        production.matches("restart_the_holder(").count(),
        2,
        "its definition and ONE caller, behind the step that needs the flag"
    );
}
