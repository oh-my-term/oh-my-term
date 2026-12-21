use super::*;

#[test]
fn the_holder_decision_is_the_installed_binary_s() {
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    let mock = INSTALLED_MOCK.clone();
    let own = omt_common::version::HOLDER;

    // The holder records the UPGRADER's own HOLDER. By the upgrader's
    // rule that is "current": `--restart-holder` would do nothing,
    // however old it is for the installed binary. The installed binary
    // (HOLDER 9.9.9, usable back to 1.9.11) knows better.
    assert_eq!(decide_holder_upgrade(Some(Some(own)), true), Nothing);
    let plan = plan_from(&mock, "9.9.9", "1.9.11", true, Some(own), true);
    assert_eq!(plan.decision, Restart, "the installed binary restarts it as asked");
    assert_eq!(plan.target_holder, "9.9.9");
    assert_eq!(plan.notice, None, "a restart is announced in the upgrader's own words");

    // The same holder without the flag: kept, and the user hears the
    // installed binary's words about ITS holder.
    let plan = plan_from(&mock, "9.9.9", "1.9.11", true, Some(own), false);
    assert_eq!(plan.decision, Keep);
    assert_eq!(plan.target_holder, "9.9.9");
    let notice = plan.notice.expect("a kept holder comes with a notice");
    assert!(notice.contains("9.9.9") && notice.contains("keeps the holder"), "{notice}");

    // A PTY-only holder keeps the old transport. The installed
    // binary supplies the precise compatibility floor in its notice.
    assert_eq!(decide_holder_upgrade(Some(Some("1.9.11")), false), KeepAndLeaveTransport);
    let plan = plan_from(&mock, "9.9.9", "1.50.0", true, Some("1.9.11"), false);
    assert_eq!(plan.decision, KeepAndLeaveTransport);
    let notice = plan.notice.expect("a kept holder comes with a notice");
    assert!(notice.contains("floor 1.50.0"), "{notice}");

    // Nothing recorded: the installed binary's call, too.
    let plan = plan_from(&mock, "9.9.9", "1.9.11", true, None, false);
    assert_eq!(plan.decision, KeepAndLeaveTransport);

    // No holder running: nothing to decide — and the installed binary
    // is not run at all (the path does not exist and nothing fails).
    let plan = crate::cmd_upgrade::holder_upgrade_plan_of(
        std::path::Path::new("/nonexistent/omtc"),
        false,
        Some("1.9.11"),
        true,
    );
    assert_eq!(plan, crate::cmd_upgrade::holder_upgrade_plan(false, Some("1.9.11"), true));
    assert_eq!(plan.decision, Nothing);
    assert_eq!(plan.notice, None);
}

#[test]
fn an_installed_binary_that_cannot_be_asked_changes_nothing() {
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    let mock = INSTALLED_MOCK.clone();

    let plan = crate::cmd_upgrade::holder_upgrade_plan_of(
        std::path::Path::new("/nonexistent/omtc"),
        true,
        Some("1.9.11"),
        true,
    );
    assert_eq!(plan.decision, KeepAndLeaveTransport);
    let notice = plan.notice.expect("the user is told");
    for part in [
        "could not ask the installed omtc",
        "HOLDER 1.9.11",
        "running it failed",
        "left as they are",
        "--restart-holder was given, and was NOT carried out",
        // issue #16, codex round 7 (P2): advice that keeps the promise —
        // a bare `omtc takeover` may recycle a holder that lost its
        // listener, so it is not what is suggested here.
        "`omtc start`",
        "`omtc takeover --keep-holder`",
        "`omtc restart`",
        "sessions stay",
    ] {
        assert!(notice.contains(part), "{part:?} is missing from: {notice}");
    }
    assert!(
        !notice.lines().any(|line| line.contains("`omtc takeover`")),
        "no bare takeover in the advice: {notice}"
    );

    let plan = temp_env::with_var("MOCK_FAIL", Some("1"), || {
        crate::cmd_upgrade::holder_upgrade_plan_of(&mock, true, Some("1.9.11"), false)
    });
    assert_eq!(plan.decision, KeepAndLeaveTransport);
    let notice = plan.notice.expect("the user is told");
    assert!(notice.contains("it exited with"), "{notice}");
    assert!(
        !notice.contains("NOT carried out"),
        "the flag was not given, so nothing is said about it: {notice}"
    );

    let plan = temp_env::with_var("MOCK_GARBAGE", Some("1"), || {
        crate::cmd_upgrade::holder_upgrade_plan_of(&mock, true, None, false)
    });
    assert_eq!(plan.decision, KeepAndLeaveTransport);
    let notice = plan.notice.expect("the user is told");
    for part in ["HOLDER <unknown>", "its answer could not be read"] {
        assert!(notice.contains(part), "{part:?} is missing from: {notice}");
    }
}

#[cfg(windows)]
#[test]
fn windows_swap_replaces_a_running_image_with_a_busy_backup() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("omtc.exe");
    let old = exe.with_extension("old.exe");
    let staged = dir.path().join("omtc.tmp.12.0");
    let sleeper = compile_mock_omtc("fn main() { std::thread::sleep(std::time::Duration::from_secs(60)); }");
    std::fs::copy(&sleeper, &exe).unwrap();
    std::fs::copy(&sleeper, &old).unwrap();
    std::fs::copy(&*INSTALLED_MOCK, &staged).unwrap();
    let mut original = std::process::Command::new(&exe).spawn().unwrap();
    let mut holder = std::process::Command::new(&old).spawn().unwrap();
    let result = crate::cmd_upgrade::windows_swap_aside(&exe, &staged, crate::cmd_upgrade::windows_move);
    let alive = original.try_wait().unwrap().is_none() && holder.try_wait().unwrap().is_none();
    for child in [&mut original, &mut holder] {
        let _ = child.kill();
        child.wait().unwrap();
    }
    assert!(alive);
    assert!(result.unwrap().exists());
    let output = std::process::Command::new(&exe).arg("version").env("MOCK_VERSION", "updated").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "updated");
}

#[test]
fn a_query_the_installed_binary_never_answers_is_abandoned() {
    // A stand-in that never answers (no env var: it must not depend on
    // the parallel tests' environment).
    let stuck = "fn main() { std::thread::sleep(std::time::Duration::from_secs(60)); }";
    let mock = compile_mock_omtc(stuck);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = crate::cmd_upgrade::ask_installed_binary_within(
            &mock,
            Some("1.9.11"),
            false,
            std::time::Duration::from_secs(1),
        );
        tx.send(answer).ok();
    });
    let answer = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the query must come back on its own — an unbounded wait hangs the upgrade");
    let err = answer.expect_err("no answer within 1s is a query that cannot be asked");
    for part in ["did not answer within", "1s", "the query was ended"] {
        assert!(err.contains(part), "{part:?} is missing from: {err}");
    }
}

#[cfg(unix)]
#[test]
fn a_query_that_is_ended_at_its_deadline_is_reaped_only_for_a_bounded_while() {
    let mut command = std::process::Command::new("sleep");
    command.arg("60");
    let started = std::time::Instant::now();
    let run = crate::cmd_upgrade::run_bounded(
        &mut command,
        crate::cmd_upgrade::Keep::Head(1024),
        std::time::Duration::from_millis(100),
        crate::cmd_upgrade::AtDeadline::EndAndReap,
    )
    .expect("a sleep is started");
    assert!(run.over_deadline, "60s outlives 100ms");
    assert!(run.ended_at_deadline, "the query child is this process's own");
    assert!(
        !run.exit_unconfirmed,
        "a child ended through its own object is confirmed gone"
    );
    assert!(run.status.is_some(), "and its status is the reaped one");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the wait past the deadline is a limit, not another wait: {:?}",
        started.elapsed()
    );
    assert!(
        !crate::runtime::is_process_running(run.pid),
        "the child is gone, pid {}",
        run.pid
    );
}

/// issue #16, codex round 10 (finding 8): once waiting the child has
/// failed (ECHILD), the number no longer proves whose process it is —
/// `Child::kill` sends by number — so the query is NOT signalled and
/// its exit is reported unconfirmed. The child here really runs, and
/// must still run afterwards.
#[cfg(unix)]
#[test]
fn a_query_whose_wait_ownership_is_lost_is_not_signalled() {
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("a child of this process");
    let pid = child.id();
    let started = std::time::Instant::now();
    assert!(matches!(
        crate::cmd_upgrade::end_at_deadline(&mut child, pid, Some("ECHILD: no child processes")),
        crate::cmd_upgrade::DeadlineEnd::Unconfirmed
    ));
    assert!(
        child.try_wait().unwrap().is_none(),
        "the child of a lost wait was not signalled and still runs"
    );
    assert!(crate::runtime::is_process_running(pid));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "nothing was waited for: {:?}",
        started.elapsed()
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn an_answer_too_heavy_to_be_a_plan_is_no_answer() {
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    let mock = INSTALLED_MOCK.clone();
    temp_env::with_var("MOCK_FLOOD", Some("1"), || {
        let err = crate::cmd_upgrade::ask_installed_binary_within(
            &mock,
            None,
            false,
            std::time::Duration::from_secs(10),
        )
        .expect_err("a flooded stdout is not an answer");
        assert!(
            err.contains("64 KiB"),
            "the weight, not the parse, is what failed: {err}"
        );
        assert!(!err.contains("could not be read"), "{err}");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_record_that_changes_hands_while_the_binary_is_asked_ends_nothing() {
    let _mocks = MOCK_ENV_LOCK.lock().unwrap();
    use crate::runtime::ProcessSnapshot;
    let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
    temp_env::with_vars(
        [("HOME", Some(temp.path().to_str().unwrap())), ("OMT_DIR", None)],
        || {
            let record = temp.path().join(".omt").join("pty-holder.pid");
            let version = temp.path().join(".omt").join("pty-holder.version");
            // Two stand-in holders: the one the snapshot names, and the
            // one the record is rewritten to name while the query runs.
            let mut snapshotted = std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .expect("a stand-in holder");
            let mut renamed = std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .expect("the stand-in the record names now");
            let snapshot = ProcessSnapshot::of(snapshotted.id());
            std::fs::write(&record, snapshotted.id().to_string()).unwrap();
            std::fs::write(&version, "1.9.11").unwrap();
            let mock = INSTALLED_MOCK.clone();
            let rewrite = format!("{}:{}", record.display(), renamed.id());
            let swap = temp_env::with_vars(
                [
                    ("MOCK_TARGET", Some("9.9.9")),
                    ("MOCK_FLOOR", Some("1.9.11")),
                    ("MOCK_ALWAYS_RESTART", Some("1")),
                    ("MOCK_REWRITE", Some(rewrite.as_str())),
                ],
                || {
                    crate::cmd_upgrade::restart_from_snapshots(
                        Some(snapshot),
                        None,
                        None,
                        Some("1.9.11"),
                        &mock,
                        true,
                    )
                },
            );
            assert!(
                matches!(
                    &swap,
                    crate::cmd_upgrade::RuntimeSwap::Incomplete(problem)
                        if problem.contains("the restart was not carried out")
                ),
                "the changed hand is refused with a reason, and the upgrade fails: {swap:?}"
            );
            // THE point: both stand-ins are still alive. The plan said
            // restart; the record changed hands while it was being
            // asked; nothing was ended on the old authorization.
            assert!(
                crate::runtime::is_process_running(snapshotted.id()),
                "the snapshotted holder must not be ended on a record that changed hands"
            );
            assert!(
                crate::runtime::is_process_running(renamed.id()),
                "the holder the record names now must not be ended either"
            );
            assert_eq!(
                crate::runtime::holder_record_pid(),
                Some(renamed.id()),
                "the rewritten record is left as it is, and said so"
            );
            snapshotted.kill().ok();
            renamed.kill().ok();
            let _ = snapshotted.wait();
            let _ = renamed.wait();
        },
    );
}

#[test]
fn the_plan_this_binary_gives_survives_its_json() {
    use crate::cmd_upgrade::{holder_upgrade_plan, HolderUpgradePlan};
    let holder = omt_common::version::HOLDER;

    let none = holder_upgrade_plan(false, Some("1.9.11"), true);
    assert_eq!(none, holder_upgrade_plan(false, None, false));
    assert_eq!(none.decision, Nothing, "no holder running: a version file says nothing");
    assert_eq!(none.notice, None);

    let plan = holder_upgrade_plan(true, Some(holder), true);
    assert_eq!(plan, HolderUpgradePlan { decision: Nothing, target_holder: holder.to_string(), notice: None });

    let plan = holder_upgrade_plan(true, Some("1.9.11"), false);
    assert_eq!(plan.decision, KeepAndLeaveTransport);
    assert!(plan.notice.as_deref().unwrap().contains("left running"));

    let plan = holder_upgrade_plan(true, Some("1.9.11"), true);
    assert_eq!(plan.decision, Restart);
    assert_eq!(plan.notice, None, "a restart needs no kept-holder notice");

    let plan = holder_upgrade_plan(true, None, false);
    assert_eq!(plan.decision, KeepAndLeaveTransport);
    assert!(plan.notice.as_deref().unwrap().contains("<unknown>"));

    for plan in [
        none,
        holder_upgrade_plan(true, Some("1.9.11"), false),
        holder_upgrade_plan(true, Some("1.9.10"), true),
    ] {
        let json = serde_json::to_string(&plan).unwrap();
        let keys: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            keys.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()),
            Some(["decision", "target_holder", "notice"].map(String::from).to_vec()),
            "{json}"
        );
        let back: HolderUpgradePlan = serde_json::from_str(&json).unwrap();
        assert_eq!(back, plan, "the upgrader reads back what this binary prints: {json}");
    }
    let json = serde_json::to_string(&holder_upgrade_plan(true, Some("1.9.10"), false)).unwrap();
    assert!(json.contains("\"keep-and-leave-transport\""), "{json}");
    let json = serde_json::to_string(&holder_upgrade_plan(true, Some("1.9.11"), false)).unwrap();
    assert!(json.contains("\"keep-and-leave-transport\""), "{json}");
}

#[test]
fn the_internal_subcommand_only_relays_the_flags_to_the_plan() {
    let src = include_str!("../../cmd_internal.rs");
    let body = src
        .split("fn cmd_internal_holder_upgrade(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("cmd_internal_holder_upgrade is in this file");
    assert!(
        body.contains("crate::cmd_upgrade::holder_upgrade_plan(holder_running, recorded.as_deref(), restart_requested)"),
        "{body}"
    );
    assert!(body.contains("serde_json::to_string(&plan)"), "{body}");
    assert!(
        !body.contains("decide_holder_upgrade(") && !body.contains("kill_process(") && !body.contains("spawn"),
        "asking is not doing: {body}"
    );
    assert!(
        src.contains("\"holder-upgrade\" => cmd_internal_holder_upgrade(&args[3..])"),
        "the subcommand is wired up"
    );
}

#[test]
fn both_entry_paths_know_the_same_flags() {
    let parse = |args: &[&str]| crate::cmd_upgrade::parse_upgrade_args(&argv(args));
    let targeted = parse(&["omtc", "upgrade", "--version", "v5.9.0-beta.1", "-y"]);
    assert_eq!(targeted.target.as_deref(), Some("5.9.0-beta.1"));
    assert!(targeted.auto_yes);
    let both = parse(&["omtc", "upgrade", "--from-manifest", "--restart-holder", "--yes"]);
    assert!(both.from_manifest && both.restart_holder && both.auto_yes, "{both:?}");
    let mut plain = parse(&["omtc", "upgrade", "--restart-holder", "-y"]);
    assert!(!plain.from_manifest && plain.restart_holder && plain.auto_yes, "{plain:?}");
    // `omtc force-self-update` is the same command.
    assert!(parse(&["omtc", "force-self-update", "--restart-holder"]).restart_holder);
    plain = parse(&["omtc", "upgrade"]);
    assert_eq!(plain, crate::cmd_upgrade::UpgradeArgs { target: None, from_manifest: false, auto_yes: false, restart_holder: false, release_host: None, no_release_fallback: false, yes_i_know_release_host: false });
    let manifest = parse(&[
        "omtc", "upgrade", "--from-manifest", "--no-release-fallback", "--yes-i-know-release-host",
        "--release-host", "https://example.invalid/dist/",
    ]);
    assert!(manifest.from_manifest && manifest.no_release_fallback && manifest.yes_i_know_release_host, "{manifest:?}");
    assert_eq!(manifest.release_host.as_deref(), Some("https://example.invalid/dist"), "trimmed, like the metainfo path");
    // A manifest-path flag is reported, not refused, on the metainfo path.
    assert!(crate::cmd_upgrade::legacy_manifest_flags(&manifest));
    assert!(!crate::cmd_upgrade::legacy_manifest_flags(&plain));

    // One parser in the file, and neither path reads the command line again.
    let production = UPGRADE_SOURCE;
    assert_eq!(
        production.matches("std::env::args()").count(),
        1,
        "the command line is read once, at the entry"
    );
    assert_eq!(
        production.matches("parse_upgrade_args(").count(),
        2,
        "its definition and ONE caller, the entry — both paths get its answer"
    );
    let manifest_body = production.split("async fn cmd_upgrade_from_manifest(").nth(1).and_then(|rest| rest.split("\n}\n").next()).unwrap();
    assert!(!manifest_body.contains("std::env::args()"), "the manifest path does not re-parse: {manifest_body}");
    assert!(manifest_body.contains("let restart_holder = flags.restart_holder;"), "{manifest_body}");
}

#[test]
fn a_holder_only_restart_starts_the_replacement_holder() {
    use crate::cmd_upgrade::Replacement::{Holder, Nothing, Transport};
    use crate::cmd_upgrade::replacement_to_start as plan;
    let ran = |transport: bool, holder: bool| crate::cmd_upgrade::Roles { transport, holder };
    assert_eq!(
        plan(ran(false, true), true),
        Holder,
        "only a holder ran, and it is gone: its replacement is started here"
    );
    assert_eq!(plan(ran(false, true), false), Nothing, "it did not end: nothing next to it");
    assert_eq!(
        plan(ran(true, true), true),
        Transport,
        "a transport ran: it brings its own holder up"
    );
    assert_eq!(plan(ran(true, false), true), Transport);
    assert_eq!(
        plan(ran(true, true), false),
        Transport,
        "the transport sorts a holder that did not end out itself"
    );
    assert_eq!(plan(ran(false, false), true), Nothing, "nothing ran");
    // Gone — whether this restart ended it or it ended on its own: the
    // function cannot tell, and must not.
    assert_eq!(
        plan(ran(false, true), true),
        Holder,
        "the holder ended on its own: a holder comes back all the same"
    );
    assert_eq!(
        plan(ran(true, false), true),
        Transport,
        "the transport ended on its own: a transport comes back all the same"
    );

    // …and the restart is told the promised roles from the ORIGINAL
    // snapshots, not from what is left to end.
    let production = UPGRADE_SOURCE;
    let snapshots = production
        .split("fn carry_out_plan(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("restart_from_snapshots is in this file");
    assert!(
        snapshots.contains("holder: holder_snapshot.is_some(),")
            && snapshots.contains("transport: daemon_snapshot.is_some(),"),
        "the promised roles are the original snapshots': {snapshots}"
    );
    assert!(
        snapshots.contains("restart_the_holder(promised, holder, daemon, worker_snapshot, exec_path)"),
        "and they travel separately from what is left to end: {snapshots}"
    );
    let body = production
        .split("fn restart_the_holder(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("restart_the_holder is in this file");
    assert!(
        body.contains("replacement_to_start(promised, holder_gone)"),
        "the choice is made from the promise and whether the holder is gone: {body}"
    );
    let arm = body.split("Replacement::Holder =>").nth(1).expect("the holder arm");
    // issue #16, codex round 9 (P1): the arm makes no look of its own.
    // The one start every holder comes from asks the seat and the
    // endpoint BEFORE anything is spawned; a holder that is answering
    // already, recorded or not, is never started over. Judging "a holder
    // is running" off the pid record first was the gap: a holder that
    // lost its record read as "none", and got a second one next to it.
    assert!(
        !arm.contains("crate::runtime::holder_snapshot()"),
        "the restart does not judge \"a holder is running\" off the record before starting: {arm}"
    );
    assert_eq!(
        arm.matches("crate::runtime::start_holder_from(exec_path)").count(),
        1,
        "one start, the shared one: {arm}"
    );
    assert!(
        arm.contains("holder_verdict(None, &ended)")
            && arm.contains("holder_verdict(Some(pid), &ended)"),
        "either way what answers is verified, and the roles already ended travel with \
         the verdict (issue #16, codex round 11, finding 6): {arm}"
    );
    assert!(
        body.find("settle_the_holder_record(target.pid())").unwrap()
            < body.find("Replacement::Holder =>").unwrap(),
        "the old record goes before the new holder writes its own: {body}"
    );
    assert!(
        !body.contains("let _ = wait_process_dead(holder_pid"),
        "whether the holder ended is looked at, not discarded: {body}"
    );
}

#[test]
fn a_plan_lands_only_where_the_snapshot_still_holds() {
    use crate::cmd_upgrade::Recheck;
    use crate::runtime::ProcessLiveness::{Alive, Dead, Unknown};
    use crate::runtime::ProcessSnapshot;
    let snap = ProcessSnapshot {
        pid: 100,
        instance: Some(7),
    };
    let read = |snapshot: &ProcessSnapshot,
                record: Option<u32>,
                record_may_be_live: bool,
                liveness: crate::runtime::ProcessLiveness,
                instance_now: Option<u64>,
                known: bool| {
        crate::cmd_upgrade::recheck_snapshot(snapshot, record, record_may_be_live, liveness, instance_now, known)
    };
    // Everything as it was.
    assert_eq!(read(&snap, Some(100), true, Alive, Some(7), true), Recheck::Same);
    // The record moved to another LIVE process: a changed hand.
    let changed = read(&snap, Some(200), true, Alive, Some(7), true);
    assert!(matches!(changed, Recheck::Changed(_)), "the record names another live pid");
    assert!(
        matches!(changed, Recheck::Changed(ref why) if why.contains("pid 200") && why.contains("live")),
        "the reason names the process the record points at: {changed:?}"
    );
    // The record names a pid that is certainly gone: stale, not a
    // changed hand — the instance decides.
    assert_eq!(read(&snap, Some(200), false, Alive, Some(7), true), Recheck::Same);
    // issue #16, codex round 8 (P1): the record names another process
    // whose state could not be read. That used to be "not alive" and
    // let the plan through; it is no evidence of anything.
    assert!(
        matches!(
            read(&snap, Some(200), true, Alive, Some(7), true),
            Recheck::Changed(_)
        ),
        "a record naming a process that may be live refuses"
    );
    // The record went missing, the process is the same: still lands.
    assert_eq!(read(&snap, None, false, Alive, Some(7), true), Recheck::Same);
    // The snapshotted process ended: nothing to do for it — unless the
    // role moved to another process that may be live.
    assert_eq!(read(&snap, None, false, Dead, None, true), Recheck::Ended);
    assert!(
        matches!(read(&snap, Some(200), true, Dead, None, true), Recheck::Changed(_)),
        "the holder ended but the role moved on: not ours to end"
    );
    // issue #16, codex round 8 (P1): whether the snapshotted process
    // is alive could not be told. `is_process_running` said "no" here
    // (a query that failed), the plan read Ended, and — where no
    // instance can be read — later judged the same number Same.
    for record in [None, Some(100), Some(200)] {
        let told = read(&snap, record, false, Unknown, Some(7), true);
        assert!(
            matches!(&told, Recheck::Changed(why) if why.contains("could not be told")),
            "record {record:?}: nothing is ended on a process that could not be asked: {told:?}"
        );
        assert!(
            matches!(
                read(&snap, record, false, Unknown, None, false),
                Recheck::Changed(_)
            ),
            "record {record:?}: on a platform without an instance reader too"
        );
    }
    // A recycled pid: another instance behind the same number.
    assert!(
        matches!(read(&snap, None, false, Alive, Some(9), true), Recheck::Changed(_)),
        "the pid now belongs to another process instance"
    );
    // The instance cannot be read now — or could not at the snapshot:
    // nothing is ended on evidence that is not there.
    assert!(
        matches!(read(&snap, None, false, Alive, None, true), Recheck::Changed(_)),
        "the instance cannot be read any more"
    );
    let unreadable_at_snapshot = ProcessSnapshot {
        pid: 100,
        instance: None,
    };
    assert!(
        matches!(
            read(&unreadable_at_snapshot, Some(100), true, Alive, Some(7), true),
            Recheck::Changed(_)
        ),
        "the instance was never verified: nothing lands"
    );
    // A platform without an instance reader (macOS): the record re-read
    // and the liveness are all the re-check says — and nothing is
    // ended there anyway: no target can be pinned without an instance.
    assert_eq!(
        read(&unreadable_at_snapshot, Some(100), true, Alive, None, false),
        Recheck::Same,
        "no reader on this platform: record + liveness it is"
    );
    assert!(
        matches!(
            read(&unreadable_at_snapshot, Some(200), true, Alive, None, false),
            Recheck::Changed(_)
        ),
        "even there a changed record refuses"
    );
}

#[test]
fn the_snapshots_bind_the_role_to_the_instance_and_the_records_to_the_ended() {
    let production = UPGRADE_SOURCE;
    let snapshots = production
        .split("fn maybe_restart_holder_and_takeover(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("maybe_restart_holder_and_takeover is in this file");
    assert!(
        snapshots.contains("crate::runtime::daemon_look()")
            && snapshots.contains("crate::runtime::holder_look()")
            && snapshots.contains("crate::runtime::slot_worker_look()"),
        "all three roles are looked at through the bracketed readers: {snapshots}"
    );
    assert!(
        snapshots.contains("unknown_reason()")
            && snapshots.contains("RuntimeSwap::Incomplete"),
        "a role that cannot be judged stops the step and is reported: {snapshots}"
    );
    for two_steps in ["is_daemon_running", "is_holder_running", "ProcessSnapshot::of"] {
        assert!(
            !snapshots.contains(two_steps),
            "the role test and the instance read are no longer two steps ({two_steps}): \
             {snapshots}"
        );
    }
    let restart = production
        .split("fn restart_the_holder(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("restart_the_holder is in this file");
    assert_eq!(
        restart.matches("crate::runtime::settle_the_transport_record(").count(),
        1,
        "the transport's record is settled, and its answer consumed: {restart}"
    );
    assert_eq!(
        restart.matches("crate::runtime::settle_the_holder_record(").count(),
        1,
        "the holder's record is settled, and its answer consumed: {restart}"
    );
    for unconditional in [
        "remove_file(holder::",
        "remove_pid_file_forced",
        "remove_file(&crate::runtime::pid_file_path()",
    ] {
        assert!(
            !restart.contains(unconditional),
            "no record is removed unconditionally ({unconditional}): {restart}"
        );
    }
    assert!(
        restart.contains("if let (Some(target), true) = (&holder_target, holder_gone)"),
        "a holder that did not end keeps its record: {restart}"
    );
    assert!(
        !restart.contains("kill_process(") && restart.matches("pin_or_leave(").count() == 3,
        "every role is pinned before any end, and every signal goes through a pin: {restart}"
    );
}

#[test]
fn a_rebuild_that_did_not_happen_fails_the_upgrade() {
    // …the entries end on the verdict.
    let production = UPGRADE_SOURCE;
    let finish = production
        .split("fn finish_runtime_swap(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("finish_runtime_swap is in this file");
    assert!(
        finish.contains("std::process::exit(1)") && finish.contains("runtime was not rebuilt"),
        "an unfinished rebuild fails the upgrade: {finish}"
    );
    assert_eq!(
        production.matches("finish_runtime_swap(").count(),
        3,
        "its definition and BOTH upgrade entries end on the verdict"
    );
    let restart = production
        .split("fn restart_the_holder(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("restart_the_holder is in this file");
    assert_eq!(
        restart.matches("RuntimeSwap::Incomplete(").count(),
        10,
        "transport did not end, holder did not end, worker did not end, a role appeared \
         during the query, another start before the transport, the transport's record \
         could not be settled, the holder's record could not be settled, holder did not \
         start, transport could not be spawned, transport never ready (the pins' \
         refusals live in pin_or_leave, before any end): {restart}"
    );
    assert!(
        !restart.contains("std::process::exit(1)"),
        "no exit inside the restart: the verdict travels to the entries"
    );
    let arm = restart
        .split("Replacement::Holder =>")
        .nth(1)
        .expect("the holder arm");
    assert!(
        arm.contains("holder_verdict(Some(pid), &ended)"),
        "the replacement is verified, not assumed: {arm}"
    );

    // issue #16, codex round 8 (P2): the verdict on a replacement
    // holder is read off the ENDPOINT and verified — there is no input
    // left by which two numbers fed in from outside make a "complete"
    // (they used to: equal → Complete, different → a takeover, exit 0).
    let verdict = production
        .split("fn holder_verdict(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("holder_verdict is in this file");
    for part in [
        "crate::runtime::endpoint_holder()",
        "crate::runtime::endpoint_holder_is(recorded)",
        "Ok(()) if started == Some(recorded) => RuntimeSwap::Complete",
        "Ok(()) => {",
        "RuntimeSwap::AnotherHolderTookOver { recorded }",
    ] {
        assert!(verdict.contains(part), "{part:?} is missing from the verdict: {verdict}");
    }
    assert_eq!(
        verdict.matches("RuntimeSwap::Incomplete(").count(),
        3,
        "a record that does not check out, a record naming no pid, an endpoint that does \
         not answer — none is a success or a takeover: {verdict}"
    );
    let start = crate::runtime::RUNTIME_SOURCE;
    assert!(
        !start.contains("unwrap_or(child_pid)"),
        "no pid is invented for whoever answers (runtime.rs)"
    );
    // …and what the real exit codes are is the business of the test
    // that runs a real restart in a process of its own
    // (`the_rebuild_is_judged_by_what_runs_afterwards`).
}
