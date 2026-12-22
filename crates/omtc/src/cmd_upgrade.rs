use std::io::Read;
use std::process::Command;

use omt_common::version::HolderVersionClass;

use crate::current_client_version;
use crate::daemon_ctl::{
    try_start_daemon_background_with_exec, wait_daemon_ready_or_report_for_version,
};

mod install;
mod restart;
mod takeover;

use install::*;
use restart::*;
use takeover::*;

/// How long to wait for the post-upgrade restarted daemon to become ready
/// (same gate as `daemon_ctl::cmd_daemon_restart`).
const RESTART_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

// upgrade

/// Top-level upgrade router.
///
/// Default path: signed-metainfo upgrade (see
/// `omtc_lib::metainfo_upgrade::upgrade_channel` for how the channel is
/// picked: `--release-host` flag, else `SC_RELEASE_HOST`, else
/// `client.conf::release_host` — flat layout, GitHub by default, written by
/// the installer — else the legacy server channel `server_url_cache` +
/// `/dist`). Fetches `<channel>/metainfo.json`, prompts the user on a version
/// diff, downloads + sha256-verifies the binary, performs the atomic swap,
/// and triggers takeover. Every metainfo/manifest is verified against the
/// pinned `release_pubkey_b64` regardless of channel.
///
/// `--release-host <url>` is a CHANNEL override for the metainfo path — the
/// flat channel it names serves versioned `.gz` artifacts, which only the
/// metainfo flow consumes. It no longer implies the legacy manifest path:
/// that path fetches the unversioned bare `{binary}` + `{binary}.manifest.json`
/// pair, which a flat (GitHub-style) channel does not publish — a 404.
///
/// Legacy bare-binary manifest path (kept ONLY for channels that really
/// publish that layout):
///   --from-manifest               explicit
///   --no-release-fallback         legacy-path flag (a no-op on the metainfo
///                                 path, which has no canonical fallback)
///   --yes-i-know-release-host     legacy-path flag
///
/// Metainfo-flow flags:
///   --yes / -y                    skip interactive y/N confirmation
///   --restart-holder              also restart a running pty-holder that is
///                                 older than the installed binary (sessions
///                                 are lost). Off by default: the holder and
///                                 its sessions are left alone, and the
///                                 upgrade says so (issue #16).
pub(crate) async fn cmd_upgrade() {
    let args: Vec<String> = std::env::args().collect();
    let flags = parse_upgrade_args(&args);
    if flags.from_manifest {
        cmd_upgrade_from_manifest(&flags).await;
        return;
    }

    cmd_upgrade_via_metainfo(&flags).await;
}

/// `omtc upgrade`'s flags, parsed ONCE for both paths (issue #16, codex
/// round 6: the manifest path re-parsed the raw arguments on its own, did
/// not know `--restart-holder`, and exited 2 on it).
#[derive(Debug, Clone, PartialEq, Eq)]
struct UpgradeArgs {
    target: Option<String>,
    /// `--from-manifest`: the legacy bare-binary path.
    from_manifest: bool,
    /// `--yes` / `-y`
    auto_yes: bool,
    /// `--restart-holder`: also restart a running pty-holder older than
    /// the installed binary (its sessions are lost).
    restart_holder: bool,
    /// `--release-host <url>`, trimmed and checked (same gate the
    /// downloader applies, so a typo'd channel fails at parse time).
    release_host: Option<String>,
    /// `--no-release-fallback` (a manifest-path flag)
    no_release_fallback: bool,
    /// `--yes-i-know-release-host` (a manifest-path flag, tests only)
    yes_i_know_release_host: bool,
}

/// The one parser behind [`UpgradeArgs`]; `args` is the full command line
/// (`omtc upgrade …`). Anything it does not know is refused with exit code
/// 2 on BOTH paths — a misspelled `--restart-holder` used to be ignored
/// silently on the metainfo path, and the holder then simply not restarted.
fn parse_upgrade_args(args: &[String]) -> UpgradeArgs {
    let mut flags = UpgradeArgs {
        target: None,
        from_manifest: false,
        auto_yes: false,
        restart_holder: false,
        release_host: None,
        no_release_fallback: false,
        yes_i_know_release_host: false,
    };
    let mut i = 2; // skip "omtc" + "upgrade"
    while i < args.len() {
        match args[i].as_str() {
            "--from-manifest" => flags.from_manifest = true,
            "--version" => {
                i += 1;
                if flags.target.is_some() {
                    eprintln!("omtc upgrade: --version may only be specified once");
                    std::process::exit(2);
                }
                flags.target = Some(omt_common::metainfo::requested_version(
                    args.get(i).map(String::as_str).unwrap_or_default(),
                ).unwrap_or_else(|err| {
                    eprintln!("omtc upgrade --version: {err}");
                    std::process::exit(2);
                }));
            }
            "--release-host" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("--release-host requires a URL");
                    std::process::exit(2);
                }
                flags.release_host = Some(crate::cli_util::normalize_release_host_arg(
                    "--release-host",
                    &args[i],
                ));
            }
            "--no-release-fallback" => flags.no_release_fallback = true,
            "--yes-i-know-release-host" => flags.yes_i_know_release_host = true,
            "--yes" | "-y" => flags.auto_yes = true,
            "--restart-holder" => flags.restart_holder = true,
            other => {
                eprintln!("omtc upgrade: unknown flag: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if flags.from_manifest && flags.target.is_some() {
        eprintln!("--version cannot be used with --from-manifest");
        std::process::exit(2);
    }
    flags
}

/// The manifest-path flags as the metainfo path reports them.
fn legacy_manifest_flags(flags: &UpgradeArgs) -> bool {
    flags.no_release_fallback || flags.yes_i_know_release_host
}

/// What `omtc upgrade` does about a pty-holder that is still running an
/// older HOLDER (issue #16, owner's decision: the sessions inside a running
/// holder are the user's — an upgrade may SAY that the holder is older, it
/// does not decide to end them). Travels between the upgrader and the
/// installed binary as `omtc internal holder-upgrade`'s one JSON line, so
/// the spellings are part of that internal interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HolderUpgradeDecision {
    /// No holder is running, or it is current: nothing to say or do.
    Nothing,
    /// Keep the holder and its sessions, and say that it is older. The
    /// installed binary's clients can use it, so a running transport may
    /// move to the new binary (takeover).
    Keep,
    /// Keep the holder and its sessions all the same — but this build cannot
    /// work with it, so the old transport stays too: nothing changes for
    /// the user until they restart.
    KeepAndLeaveTransport,
    /// End it now (`--restart-holder`): its sessions are lost, and the
    /// installed binary starts the next one.
    Restart,
}

/// Pure half of the decision. `recorded` is what the RUNNING holder recorded
/// — `None` when none runs, `Some(None)` when it recorded nothing readable.
/// Nothing but `restart_requested` ever ends a holder.
pub(crate) fn decide_holder_upgrade(
    recorded: Option<Option<&str>>,
    restart_requested: bool,
) -> HolderUpgradeDecision {
    let Some(recorded) = recorded else {
        return HolderUpgradeDecision::Nothing;
    };
    if !restart_requested && !recorded.is_some_and(omt_common::version::holder_hosts_acp) {
        return HolderUpgradeDecision::KeepAndLeaveTransport;
    }
    match holder_class(recorded) {
        HolderVersionClass::Current => HolderUpgradeDecision::Nothing,
        _ if restart_requested => HolderUpgradeDecision::Restart,
        // Usable by this build's clients, on every platform: the transport
        // may move over.
        HolderVersionClass::Proves | HolderVersionClass::Legacy => HolderUpgradeDecision::Keep,
        // Not known to be usable: nothing changes for the user.
        HolderVersionClass::TooOld | HolderVersionClass::Unknown => {
            HolderUpgradeDecision::KeepAndLeaveTransport
        }
    }
}

/// Where what a running holder recorded stands relative to this build; a
/// holder that recorded nothing readable is `Unknown` — which is NOT the
/// same as known-too-old (issue #16, codex round 6: the two were told
/// apart in no message).
pub(crate) fn holder_class(recorded: Option<&str>) -> HolderVersionClass {
    recorded.map_or(HolderVersionClass::Unknown, omt_common::version::holder_version_class)
}

/// What the user is told about a holder the upgrade left running: `None`
/// for a current holder (there is nothing to say). The words follow the
/// class — a holder known to be below the compatibility floor cannot be
/// connected to on Windows, one whose version is not readable merely has
/// to prove itself there (issue #16, codex round 6).
fn holder_left_running_notice(
    class: HolderVersionClass,
    recorded: Option<&str>,
    target_holder: &str,
) -> Option<String> {
    // Nothing recorded reads as nothing recorded, whatever whitespace says.
    let recorded = recorded.map(str::trim).filter(|recorded| !recorded.is_empty());
    let shown = recorded.unwrap_or("<unknown>");
    let floor = omt_common::version::HOLDER_COMPATIBLE_SINCE;
    match class {
        HolderVersionClass::Current => None,
        HolderVersionClass::Legacy => Some(format!(
            "[self-update] the running pty-holder is HOLDER {shown}, older than the \
             installed omtc (HOLDER {target_holder}). It was left running so your sessions \
             stay. The current sessions are \
             kept; what this upgrade changed on the holder side — its security fixes \
             included — takes effect only after `omtc restart`, and that restart ends the \
             sessions still open at the time. The holder also predates holder-side IPC \
             authentication (issue #16): run `omtc restart` when convenient."
        )),
        HolderVersionClass::Proves if omt_common::version::holder_can_hibernate_for_upgrade(shown) => Some(format!(
            "[self-update] HOLDER {shown} will hand off to {target_holder} once terminals close and all agents can safely sleep. Running tasks and pinned agents stay active."
        )),
        HolderVersionClass::Proves if omt_common::version::holder_hosts_acp(shown) => Some(format!(
            "[self-update] HOLDER {shown} was left running to preserve sessions. HOLDER {target_holder} activates automatically after the old holder exits when idle. Older holders need all viewers disconnected for at least five minutes. No forced restart is required."
        )),
        HolderVersionClass::Proves => Some(format!(
            "[self-update] the running pty-holder is HOLDER {shown}, older than the \
             installed omtc (HOLDER {target_holder}). It was left running so your sessions \
             stay. The current sessions are \
             kept; what this upgrade changed on the holder side — its security fixes \
             included — takes effect only after `omtc restart`, and that restart ends the \
             sessions still open at the time — run it when convenient."
        )),
        HolderVersionClass::TooOld => Some(format!(
            // Only Windows cannot connect to a holder below the floor: on
            // Unix a holder of any age is reached without a handshake.
            "[self-update] the running pty-holder is HOLDER {shown}, older than the \
             installed omtc (HOLDER {target_holder}). It was left running so your sessions \
             stay. This omtc supports holders back to \
             HOLDER {floor}: on Windows its `omtc` commands cannot connect to this one until \
             it is restarted — run `omtc restart` when convenient (it interrupts the sessions \
             open then)."
        )),
        HolderVersionClass::Unknown => Some(format!(
            // Not "cannot connect": whether this holder can prove its
            // identity is exactly what is not known — no age is inferred
            // (issue #16, codex round 7: "cannot prove" used to be worded
            // as "older than the floor").
            "[self-update] the running pty-holder recorded no version this omtc can read \
             ({shown}); the installed omtc is HOLDER {target_holder}. It was left running so \
             your sessions stay. The `omtc` commands of this \
             build on Windows ask the holder \
             to prove its identity; a holder that cannot prove it cannot be connected to \
             there until it is restarted. Run `omtc restart` when convenient (it \
             interrupts the sessions open then)."
        )),
    }
}

/// What to do about a running pty-holder after the swap, and what to tell
/// the user — decided by the binary that was just INSTALLED, not by the
/// upgrader (issue #16, codex round 6).
/// What to do about a running pty-holder after the swap, and what to tell
/// the user — decided by the binary that was just INSTALLED, not by the
/// upgrader (issue #16, codex round 6).
///
/// The upgrader is the OLD omtc: its `omtc upgrade` code runs on until the
/// end, but from now on the holder is used by the NEW binary's clients, and
/// whether they can work with it is the new binary's compatibility range
/// that decides. Judged by the upgrader's own constants the answer was
/// wrong in both directions: a holder recording the upgrader's own HOLDER
/// read as "current — nothing to restart" however old it is for the new
/// binary (`--restart-holder` silently did nothing), and a holder the new
/// binary cannot use read as usable. So the upgrader asks
/// (`omtc internal holder-upgrade`) and acts on the answer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HolderUpgradePlan {
    pub(crate) decision: HolderUpgradeDecision,
    /// The installed binary's HOLDER, for the messages.
    pub(crate) target_holder: String,
    /// What to tell the user when the holder is left running; `None` when
    /// there is nothing to say.
    pub(crate) notice: Option<String>,
}

/// Said wherever `omtc upgrade` ends without replacing the binary: the
/// flag only acts on an upgrade that did (issue #16, codex round 6 — it
/// used to fall through without a word).
const RESTART_HOLDER_DID_NOTHING: &str = "[upgrade] nothing was upgraded, so --restart-holder did nothing. \
 To restart a running pty-holder as it is, run `omtc restart` (it interrupts the sessions \
 open then).";

/// See [`RESTART_HOLDER_DID_NOTHING`].
fn say_restart_holder_did_nothing(restart_holder: bool) {
    if restart_holder {
        eprintln!("{RESTART_HOLDER_DID_NOTHING}");
    }
}

/// The plan as THIS binary gives it (what `omtc internal holder-upgrade`
/// prints): the decision by the rule above, in this binary's terms, with
/// the words that go with it.
pub(crate) fn holder_upgrade_plan(
    holder_running: bool,
    recorded: Option<&str>,
    restart_requested: bool,
) -> HolderUpgradePlan {
    let decision = decide_holder_upgrade(
        holder_running.then_some(recorded),
        restart_requested,
    );
    let notice = if decision == HolderUpgradeDecision::KeepAndLeaveTransport
        && matches!(holder_class(recorded), HolderVersionClass::Legacy | HolderVersionClass::Proves)
    {
        Some("The PTY-only holder and transport were left running. Finish active sessions before running omtc restart once to migrate to omtc-holder. Restart ends terminals and interrupts active Agent requests.".into())
    } else {
        matches!(decision, HolderUpgradeDecision::Keep | HolderUpgradeDecision::KeepAndLeaveTransport)
            .then(|| holder_left_running_notice(holder_class(recorded), recorded, omt_common::version::HOLDER))
            .flatten()
    };
    HolderUpgradePlan {
        decision,
        target_holder: omt_common::version::HOLDER.to_string(),
        notice,
    }
}

/// The plan for the holder the upgrader sees, from the installed binary at
/// `exec_path`. No holder running is nothing to ask. When the installed
/// binary cannot be asked — it will not run, exits with an error, or says
/// nothing sensible (a downgrade to a build without the subcommand) — no
/// decision is made about the holder at all: it and the transport stay as
/// they are and the user is told ([`plan_without_the_installed_binary`]).
#[cfg(test)]
fn holder_upgrade_plan_of(
    exec_path: &std::path::Path,
    holder_running: bool,
    recorded: Option<&str>,
    restart_requested: bool,
) -> HolderUpgradePlan {
    holder_upgrade_plan_sourced(exec_path, holder_running, recorded, restart_requested).0
}

/// [`holder_upgrade_plan_of`] with WHO wrote the plan's notice
/// ([`PlanSource`]): the installed binary's own words when it answered,
/// the upgrader's when it could not be asked or there was nothing to ask.
fn holder_upgrade_plan_sourced(
    exec_path: &std::path::Path,
    holder_running: bool,
    recorded: Option<&str>,
    restart_requested: bool,
) -> (HolderUpgradePlan, PlanSource) {
    if !holder_running {
        return (
            holder_upgrade_plan(false, recorded, restart_requested),
            PlanSource::Upgrader,
        );
    }
    match ask_installed_binary(exec_path, recorded, restart_requested) {
        Ok(plan) => (plan, PlanSource::InstalledBinary),
        Err(reason) => (
            plan_without_the_installed_binary(recorded, &reason, restart_requested),
            PlanSource::Upgrader,
        ),
    }
}

/// [`holder_upgrade_plan`] asked of the installed binary:
/// `omtc internal holder-upgrade --holder-running [--recorded=<version>]
/// [--restart-holder]`, one JSON [`HolderUpgradePlan`] on stdout.
fn ask_installed_binary(
    exec_path: &std::path::Path,
    recorded: Option<&str>,
    restart_requested: bool,
) -> Result<HolderUpgradePlan, String> {
    ask_installed_binary_within(exec_path, recorded, restart_requested, PLAN_ANSWER_TIMEOUT)
}

/// How long the installed binary gets to answer ([`ask_installed_binary`]).
/// The wait used to be unbounded (issue #16, codex round 7, P1): a wedged
/// child hung the upgrade forever, and the pid snapshot aged past its
/// processes meanwhile. A query that does not answer in time is a query
/// that cannot be asked — nothing is decided on it.
const PLAN_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The most the answer may weigh: one JSON line, never a stream (issue #16,
/// codex round 7, small item). More than this is a wrong answer.
const PLAN_ANSWER_LIMIT: usize = 64 * 1024;

/// Query the installed binary's own client version (`omtc version`).
///
/// During `omtc upgrade --restart-holder`, this process is still the OLD
/// binary in memory while the freshly spawned daemon stamps the NEW binary's
/// version into `terminal.version`. Comparing against `current_client_version()`
/// compares the new daemon's stamp against the old upgrader's compiled-in
/// version and falsely times out after `RESTART_READY_TIMEOUT`.
fn installed_binary_version(exec_path: &std::path::Path) -> Option<String> {
    let mut command = Command::new(exec_path);
    command.arg("version");
    let run = run_bounded(
        &mut command,
        Keep::Head(256),
        PLAN_ANSWER_TIMEOUT,
        AtDeadline::EndAndReap,
    )
    .ok()?;
    if run.wait_failed.is_some() || run.over_deadline || run.out.over || run.out.failed.is_some() {
        return None;
    }
    if !run.status.is_some_and(|status| status.success()) {
        return None;
    }
    let out = String::from_utf8(run.out.kept).ok()?;
    let version = out.trim();
    if version.is_empty() || version.contains(char::is_whitespace) {
        return None;
    }
    Some(version.to_string())
}

/// [`ask_installed_binary`] with the deadline spelled out (the tests give
/// the stand-in far less than production does). The deadline is ONE for
/// everything the query waits for (issue #16, codex round 8, P1): the
/// child's exit, the end of both of its pipes, and the reading. It used to
/// cover the child's exit alone — a child that exited while a process it
/// had started still held the output open left the upgrader in a `join`
/// without end, and the answer grew in memory until that ended. What is
/// read is bounded as it arrives ([`Keep::Head`]), not weighed at EOF.
fn ask_installed_binary_within(
    exec_path: &std::path::Path,
    recorded: Option<&str>,
    restart_requested: bool,
    deadline: std::time::Duration,
) -> Result<HolderUpgradePlan, String> {
    let mut command = Command::new(exec_path);
    command.args(["internal", "holder-upgrade", "--holder-running"]);
    if let Some(recorded) = recorded {
        command.arg(format!("--recorded={recorded}"));
    }
    if restart_requested {
        command.arg("--restart-holder");
    }
    let run = run_bounded(
        &mut command,
        Keep::Head(PLAN_ANSWER_LIMIT),
        deadline,
        AtDeadline::EndAndReap,
    )
    .map_err(|err| format!("running it failed: {err}"))?;
    if let Some(why) = &run.wait_failed {
        return Err(format!("waiting for it failed: {why}"));
    }
    if run.over_deadline {
        // Nothing is decided on an answer this late — this caller changes
        // nothing on a failed query. The child was this process's own: it
        // was asked to end through this process's own object, and its
        // exit either confirmed or said to be unconfirmed.
        return Err(if run.ended_at_deadline {
            if run.exit_unconfirmed {
                format!(
                    "it did not answer within {}s; it was asked to end and its exit was not \
                     confirmed within {:?}",
                    deadline.as_secs(),
                    QUERY_REAP_WAIT
                )
            } else {
                format!(
                    "it did not answer within {}s; the query was ended",
                    deadline.as_secs()
                )
            }
        } else {
            match run.status {
            Some(status) => format!(
                "it exited with {status}, but its output was still open {}s after it was \
                 started (a process it started holds it); the query was abandoned",
                deadline.as_secs()
            ),
            None => format!(
                "it did not answer within {}s, and nothing was reaped",
                deadline.as_secs()
            ),
            }
        });
    }
    if run.out.over {
        return Err(format!(
            "its answer weighed more than the {} KiB an answer may weigh",
            PLAN_ANSWER_LIMIT / 1024
        ));
    }
    if let Some(why) = &run.out.failed {
        return Err(format!("its answer could not be read ({why})"));
    }
    let status = run
        .status
        .expect("a run that is not over its deadline saw the child end");
    if !status.success() {
        return Err(format!("it exited with {}", status));
    }
    serde_json::from_slice(&run.out.kept).map_err(|err| format!("its answer could not be read: {err}"))
}

/// The installed binary could not be asked (`reason`). Nothing is known
/// about what its clients can use, so nothing is changed: the holder and
/// the transport stay, and so does every session — the one thing that is
/// certain to be safe. The user is told, including that `--restart-holder`
/// was not carried out when they gave it. The advice names only commands
/// that keep this promise: bare `omtc takeover` may recycle a holder that
/// lost its listener (sessions and all), so the move goes through
/// `omtc start` — which re-derives what the holder is owed — or
/// `omtc takeover --keep-holder` (issue #16, codex round 7).
fn plan_without_the_installed_binary(
    recorded: Option<&str>,
    reason: &str,
    restart_requested: bool,
) -> HolderUpgradePlan {
    let recorded = recorded.unwrap_or("<unknown>");
    let asked = if restart_requested {
        " --restart-holder was given, and was NOT carried out."
    } else {
        ""
    };
    HolderUpgradePlan {
        decision: HolderUpgradeDecision::KeepAndLeaveTransport,
        target_holder: omt_common::version::HOLDER.to_string(),
        notice: Some(format!(
            "[self-update] could not ask the installed omtc whether it can use the running \
             pty-holder (HOLDER {recorded}): {reason}. The holder and the transport were \
             left as they are — so nothing changes, holder-side fixes included, until you \
             act.{asked} Run `omtc status` \
             once the installed omtc works, then `omtc start` (it keeps an older holder \
             and moves the transport only when that is safe) or \
             `omtc takeover --keep-holder` to move the transport (sessions stay); \
             `omtc restart` rebuilds both (live sessions are lost)."
        )),
    }
}

/// After the swap: do what the INSTALLED binary says about a running
/// pty-holder (issue #16 — it is not restarted unless `--restart-holder`
/// was given; codex round 6 — the decision is the installed binary's, see
/// [`holder_upgrade_plan_of`]), and move a running transport to the new
/// binary (`omtc takeover`) when the holder it uses is one the new binary
/// can work with.
fn maybe_restart_holder_and_takeover(
    exec_path: &std::path::Path,
    restart_holder: bool,
) -> RuntimeSwap {
    // Snapshots first (issue #16, codex rounds 7 and 8, P1): the query
    // below can take seconds, and what is acted on afterwards is the
    // snapshotted INSTANCE — never a bare number aged past its process.
    // Each snapshot ties the role test to the instance: the instance is
    // read on both sides of it (`runtime::daemon_snapshot`). A role that
    // is absent here is absent from the restart for good — whatever
    // takes it afterwards is not ended, and its record is not removed.
    // Each look keeps "absent" and "could not be told" apart (issue #16,
    // codex round 10, finding 5): a role whose evidence cannot be read is
    // NOT a role that is absent, and no record is removed nor a second
    // process started on that reading. Nothing is changed here then.
    let daemon_look = crate::runtime::daemon_look();
    let holder_look = crate::runtime::holder_look();
    let worker_look = crate::runtime::slot_worker_look();
    for (name, look) in [
        ("transport", &daemon_look),
        ("pty-holder", &holder_look),
        ("launcher's worker", &worker_look),
    ] {
        if let Some(reason) = look.unknown_reason() {
            eprintln!(
                "[self-update] the {name} could not be judged: {reason}. Nothing was ended, \
                 removed or started — re-run `omtc upgrade` once that can be read, or run \
                 `omtc status`."
            );
            return RuntimeSwap::Incomplete(format!(
                "the {name} could not be judged ({reason}), so nothing was changed"
            ));
        }
    }
    let daemon_snapshot = daemon_look.snapshot();
    let holder_snapshot = holder_look.snapshot();
    // The launcher's worker: only the one THIS look can show to be one of
    // this instance's is ever ended (issue #16, codex round 9, finding 4).
    let worker_snapshot = worker_look.snapshot();
    // What the RUNNING holder recorded (`None`: nothing readable, or no
    // holder). A version file left behind by one that is gone says nothing.
    let recorded = holder_snapshot
        .as_ref()
        .and_then(|_| crate::runtime::recorded_holder_version());
    restart_from_snapshots(
        holder_snapshot,
        daemon_snapshot,
        worker_snapshot,
        recorded.as_deref(),
        exec_path,
        restart_holder,
    )
}

/// How the runtime rebuild the upgrade promised went — what the two
/// upgrade entries turn into their exit (issue #16, codex round 7, P2:
/// failures used to be printed and the upgrade exited 0, so a script read
/// a half-rebuilt runtime as success).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RuntimeSwap {
    /// The holder and the transport are as the step intended: kept, moved,
    /// or rebuilt and answering.
    Complete,
    /// The holder that answers was not started by this restart, and is
    /// VERIFIED to be a live holder of this installation behind the
    /// endpoint: another omtc got there first (codex round 8, P2 — any
    /// number the record happened to name used to do). Not a failure — a
    /// holder is serving — but the user is told, because this restart
    /// promised one of its own.
    AnotherHolderTookOver { recorded: u32 },
    /// The binary is installed, but the runtime did not come back as the
    /// step intended. The string says what is missing; the upgrade fails.
    Incomplete(String),
}

/// The two upgrade entries' ending after the post-swap step: a runtime
/// that did not rebuild FAILS the upgrade (exit 1); another instance
/// having taken the holder over is said and the upgrade succeeds; a
/// completed rebuild ends quietly.
fn finish_runtime_swap(swap: RuntimeSwap) {
    match swap {
        RuntimeSwap::Complete => {}
        RuntimeSwap::AnotherHolderTookOver { recorded } => {
            crate::cli_util::write_stderr_line(format_args!(
                "[self-update] the pty-holder that answers (pid {recorded}) was started by \
                 another omtc, not by this restart: another got there first. `omtc status` \
                 shows which holder is running; run `omtc restart` if you want one started \
                 afresh (the sessions open then are lost)."
            ));
        }
        RuntimeSwap::Incomplete(problem) => {
            crate::cli_util::write_stderr_line(format_args!(
                "[upgrade] the new omtc is installed, but the runtime was not rebuilt: \
                 {problem}"
            ));
            std::process::exit(1);
        }
    }
}

/// Who wrote a plan's notice (issue #16, codex round 8, P2): the INSTALLED
/// binary — free text from another build, whose words about the transport
/// are not this upgrade's to vouch for — or THIS upgrader, when the
/// installed binary could not be asked and the upgrader explains that
/// itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanSource {
    InstalledBinary,
    Upgrader,
}

/// The whole post-swap step on snapshots taken up front: ask the installed
/// binary for its plan, take the step the USER authorized
/// ([`post_swap_step`]), and end nothing the snapshot no longer holds
/// ([`rechecked_holder`] / [`rechecked_daemon`]). The verdict tells the
/// entries whether the runtime really came back ([`RuntimeSwap`]).
///
/// A plan's `notice` is said in its own place (issue #16, codex round 8,
/// P2). The installed omtc's words may be ANOTHER build's — the previous
/// baseline's answer to `keep` already said "the transport was moved" —
/// and were printed first, as they were, before this upgrade had done
/// anything. Now they are labelled as whose they are and said only AFTER
/// this upgrade's own conclusions about the transport
/// ([`carry_out_plan`]). The upgrader's own explanation (the installed
/// binary could not be asked) is this upgrade's to say where it always
/// did: first.
fn restart_from_snapshots(
    holder_snapshot: Option<crate::runtime::ProcessSnapshot>,
    daemon_snapshot: Option<crate::runtime::ProcessSnapshot>,
    worker_snapshot: Option<crate::runtime::ProcessSnapshot>,
    recorded: Option<&str>,
    exec_path: &std::path::Path,
    restart_holder: bool,
) -> RuntimeSwap {
    let (plan, source) = holder_upgrade_plan_sourced(
        exec_path,
        holder_snapshot.is_some(),
        recorded,
        restart_holder,
    );
    if source == PlanSource::Upgrader && let Some(notice) = &plan.notice {
        eprintln!("{notice}");
    }
    let swap = carry_out_plan(
        &plan,
        holder_snapshot,
        daemon_snapshot,
        worker_snapshot,
        recorded,
        exec_path,
        restart_holder,
    );
    if source == PlanSource::InstalledBinary && let Some(notice) = &plan.notice {
        crate::cli_util::write_stderr_line(format_args!(
            "[self-update] the installed omtc's own words about the pty-holder it keeps — \
             what this upgrade did to the transport is said above, not here: {notice}"
        ));
    }
    swap
}

/// [`restart_from_snapshots`] without the asking: the step the user
/// authorized, carried out, and reported by its RESULT — the transport's
/// state is never inferred from a plan or from a supervisor's failure, only
/// from what was observed (issue #16, codex rounds 7 and 8, P2).
fn carry_out_plan(
    plan: &HolderUpgradePlan,
    holder_snapshot: Option<crate::runtime::ProcessSnapshot>,
    daemon_snapshot: Option<crate::runtime::ProcessSnapshot>,
    worker_snapshot: Option<crate::runtime::ProcessSnapshot>,
    recorded: Option<&str>,
    exec_path: &std::path::Path,
    restart_holder: bool,
) -> RuntimeSwap {
    // issue #16, codex round 7 (P1): what may be ACTED on is not the plan
    // alone — whether the sessions in the holder may be ended is the
    // user's, said on this command line or not at all (`post_swap_step`).
    let (step, not_carried_out) = post_swap_step(plan, restart_holder);
    if let Some(note) = not_carried_out {
        eprintln!("{note}");
    }
    if step == PostSwapStep::Restart {
        let running = recorded.unwrap_or("<unknown>");
        eprintln!(
            "[self-update] restarting pty-holder (HOLDER {running} → {}) as asked with \
             --restart-holder: the sessions in it are lost",
            plan.target_holder
        );
        // issue #16, codex round 8 (P2): WHAT the restart is to bring back
        // is read off the ORIGINAL snapshots — the roles that were running
        // when the upgrade looked. WHICH old processes still need ending is
        // read off the re-check below. The two used to be the same pair of
        // values: a role that ended on its own while the installed binary
        // was being asked was re-checked as "nothing there" and read as
        // "never ran" — nothing was started for it, and the upgrade exited
        // 0 over a runtime that was not rebuilt.
        let promised = Roles {
            holder: holder_snapshot.is_some(),
            transport: daemon_snapshot.is_some(),
        };
        // The query took time: what the snapshots named may have ended or
        // changed hands. Nothing is ended on a snapshot that no longer
        // holds; the user re-runs `omtc upgrade --restart-holder` on the
        // new state.
        let re_holder = holder_snapshot.as_ref().map(rechecked_holder).transpose();
        let re_daemon = daemon_snapshot.as_ref().map(rechecked_daemon).transpose();
        let (holder, daemon) = match (re_holder, re_daemon) {
            (Ok(holder), Ok(daemon)) => (holder.flatten(), daemon.flatten()),
            (Err(reason), _) | (_, Err(reason)) => {
                eprintln!(
                    "[self-update] the restart was NOT carried out: {reason} — nothing was \
                     ended. Re-run `omtc upgrade --restart-holder` (or `omtc restart`) once \
                     you know what is running; `omtc status` shows the records."
                );
                return RuntimeSwap::Incomplete(format!(
                    "the restart was not carried out ({reason}); the holder and the \
                     transport were left as they are"
                ));
            }
        };
        return restart_the_holder(promised, holder, daemon, worker_snapshot, exec_path);
    }
    // Move a running transport to the installed binary. EVERY takeover the
    // upgrade starts carries `--keep-holder` (issue #16, codex round 9,
    // P1): nobody authorized this upgrade to end sessions, so the transport
    // it starts must never be able to — at its start or on a reconnect
    // (`takeover_arguments`). The holder's record plays no part in that:
    // read aright, unreadable or gone, whether a holder may still own
    // sessions is not this upgrade's to decide, and it does not try.
    // The transport's state is said by its RESULT (issue #16, codex round
    // 7, P2): "moved" only when the takeover supervisor reports READY. And
    // by nothing else (codex round 8, P2): not receiving READY says
    // nothing about the transport that was running — omts can end the old
    // connection first, and the worker report a failed handshake after —
    // so every other outcome reports what WAS observed and sends the user
    // to `omtc status` for the rest.
    if let Some(args) = takeover_arguments(step) {
        match &daemon_snapshot {
            Some(snapshot) => {
                tracing::info!("transport running (pid {}), starting takeover", snapshot.pid);
                match move_transport(exec_path, args) {
                    TransportMove::Moved => eprintln!(
                        "[self-update] the transport was moved to the new omtc."
                    ),
                    TransportMove::Parked => eprintln!(
                        "[self-update] the takeover was parked — the supervisor said the \
                         server denied this agent as inactive — so nothing was moved by this \
                         upgrade. What the transport that was running does now was not \
                         checked here; `omtc status` shows. After the account is reactivated, \
                         run `omtc resume`."
                    ),
                    TransportMove::Unconfirmed(why) => eprintln!(
                        "[self-update] the takeover was started but did not report completion \
                         ({why}). What the transport that was running does now was not checked \
                         here; `omtc status` shows which omtc it runs. `omtc takeover \
                         --keep-holder` moves it when you are ready (sessions stay)."
                    ),
                    TransportMove::Failed(reason) => eprintln!(
                        "[self-update] the takeover did not complete ({reason}). What the \
                         transport that was running does now was not checked here: `omtc \
                         status` shows which omtc it runs, and `omtc start` (or `omtc \
                         takeover --keep-holder`, sessions stay) moves it once the new omtc \
                         is in place."
                    ),
                }
            }
            None => {
                eprintln!("[self-update] no transport was running when the upgrade looked — nothing to move.");
            }
        }
    } else if step == PostSwapStep::LeaveAsIs {
        // The transport stays (with the holder it belongs to, or next to
        // nothing after the restart note above): said as it is — this
        // upgrade started no takeover, and what it runs is what it ran.
        match &daemon_snapshot {
            Some(_) => eprintln!(
                "[self-update] the transport stays as it is — this upgrade started no \
                 takeover for it. Which omtc it runs was not checked here; `omtc status` \
                 shows."
            ),
            None => eprintln!("[self-update] no transport was running when the upgrade looked."),
        }
    }
    // Everything the step intended is in place: the holder was kept or
    // there was none, and the transport move (if one was due) was waited
    // for and reported by its result.
    RuntimeSwap::Complete
}

/// Whether a restart plan may still land on the process the snapshot named.
/// Pure — the caller reads the record, the liveness and the instance right
/// before anything is ended (issue #16, codex round 7, P1).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Recheck {
    /// The snapshot still holds: the same pid is alive, the record does not
    /// name another process that may be live, and the instance is the
    /// snapshotted one where the platform can tell.
    Same,
    /// The snapshotted process has ended: nothing to do for it.
    Ended,
    /// Something differs — the record, the instance, or the evidence.
    /// The string says what; the restart ends nothing.
    Changed(String),
}

/// `record`: what the role's record names NOW (raw). `record_may_be_live`:
/// whether that process is alive OR could not be asked — both count, only
/// "certainly gone" does not. `snapshot_liveness`: the snapshotted process
/// as it is now, with "could not tell" kept apart from "gone" (issue #16,
/// codex round 8, P1: `is_process_running` answers false for a query that
/// failed, and a number that could not be asked was judged ended, or — on
/// a platform without an instance reader — judged the same).
fn recheck_snapshot(
    snapshot: &crate::runtime::ProcessSnapshot,
    record_pid: Option<u32>,
    record_may_be_live: bool,
    snapshot_liveness: crate::runtime::ProcessLiveness,
    instance_now: Option<u64>,
    instances_known_here: bool,
) -> Recheck {
    use crate::runtime::ProcessLiveness;
    let pid = snapshot.pid;
    let role_moved_on = || {
        match record_pid {
            // The record names another process that may be live: the role
            // moved on — the plan must not end that one on this
            // authorization.
            Some(record) if record != pid && record_may_be_live => Recheck::Changed(format!(
                "the process it snapshotted (pid {pid}) is gone, but the record now names \
                 pid {record}, which may be live"
            )),
            _ => Recheck::Ended,
        }
    };
    match snapshot_liveness {
        ProcessLiveness::Dead => return role_moved_on(),
        ProcessLiveness::Unknown => {
            return Recheck::Changed(format!(
                "whether the process it snapshotted (pid {pid}) is still running could not be \
                 told"
            ))
        }
        ProcessLiveness::Alive => {}
    }
    if let Some(record) = record_pid
        && record != pid
        && record_may_be_live
    {
        return Recheck::Changed(format!(
            "the record no longer names pid {pid} but pid {record}, which may be live"
        ));
    }
    // The pid is alive and the record is gone, stale, or still this one:
    // the INSTANCE decides where there is one to read (a pid is recycled,
    // an instance never changes). Where the platform cannot read instances
    // (macOS), the record re-read and the liveness are all this says — and
    // nothing is ended there anyway: a restart target cannot be pinned
    // without an instance (`runtime::RestartTarget::pinned`).
    match (instances_known_here, snapshot.instance, instance_now) {
        (false, _, _) => Recheck::Same,
        (true, None, _) => Recheck::Changed(format!(
            "the instance of pid {pid} could not be read at the snapshot, so it cannot be \
             verified now"
        )),
        (true, Some(_), None) => Recheck::Changed(format!(
            "the instance of pid {pid} cannot be read any more"
        )),
        (true, Some(then), Some(now)) if now != then => Recheck::Changed(format!(
            "pid {pid} now belongs to another process instance"
        )),
        (true, Some(_), Some(_)) => Recheck::Same,
    }
}

/// [`recheck_snapshot`] for the holder the restart snapshots, with the
/// facts read NOW: `Ok(None)` — it ended; `Err` — the restart ends nothing.
fn rechecked_holder(
    snapshot: &crate::runtime::ProcessSnapshot,
) -> Result<Option<crate::runtime::ProcessSnapshot>, String> {
    recheck_one(snapshot, crate::runtime::holder_record_pid())
}

/// [`recheck_snapshot`] for the transport ([`rechecked_holder`]).
fn rechecked_daemon(
    snapshot: &crate::runtime::ProcessSnapshot,
) -> Result<Option<crate::runtime::ProcessSnapshot>, String> {
    recheck_one(snapshot, crate::runtime::transport_record_pid())
}

fn recheck_one(
    snapshot: &crate::runtime::ProcessSnapshot,
    record: Option<u32>,
) -> Result<Option<crate::runtime::ProcessSnapshot>, String> {
    let record_may_be_live = record
        .map(crate::runtime::process_liveness)
        .is_some_and(|liveness| liveness != crate::runtime::ProcessLiveness::Dead);
    match recheck_snapshot(
        snapshot,
        record,
        record_may_be_live,
        crate::runtime::process_liveness(snapshot.pid),
        omtc_lib::uds_client::process_instance(snapshot.pid),
        crate::runtime::process_instances_are_known(),
    ) {
        Recheck::Same => Ok(Some(*snapshot)),
        Recheck::Ended => Ok(None),
        Recheck::Changed(reason) => Err(reason),
    }
}

/// What `omtc upgrade` does about what is running once the installed binary
/// has answered — see [`post_swap_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostSwapStep {
    /// End the holder — and, if one runs, the transport with it — and let
    /// the installed binary start them afresh. Only ever on the user's
    /// `--restart-holder`.
    Restart,
    /// Move a running transport to the installed binary, keeping the
    /// holder (`--keep-holder`) whatever its record says.
    Takeover,
    /// Change nothing: the holder and the transport stay as they are.
    LeaveAsIs,
}

/// The step the upgrader may take, from the installed binary's plan, from
/// whether a holder is running, and from whether the USER allowed sessions
/// to end (`restart_holder`). The installed binary judges COMPATIBILITY —
/// whether its clients can use the holder; whether the holder may be ENDED
/// is not its call, it is the user's, given (or not) on the upgrader's
/// command line (issue #16, codex round 7, P1). The execution used to look
/// at `plan.decision == Restart` and nothing else, so a plan of `restart`
/// from the installed binary restarted the holder — its sessions lost — and
/// said "as asked" with `--restart-holder` nowhere on the command line; one
/// released build with that contract wrong would have been enough.
///
/// A `restart` the user did not ask for is not carried out: nothing
/// changes, as after `keep-and-leave-transport`, and the second item says
/// so ([`restart_not_asked_for`]).
///
/// EVERY takeover keeps the holder (issue #16, codex round 9, P1): the
/// ordinary one goes through the ordinary ensure, whose first step is the
/// orphan sweep and which recycles a holder that lost its listener — and
/// "a holder is running" used to be read off the pid record. With the
/// record missing or unreadable that read "no holder", and the default
/// upgrade handed the transport a takeover able to end sessions nobody
/// asked it to end. The step no longer looks at the holder at all: the
/// same rule the autostart recovery runs under (`cmd_lifecycle::
/// start_decision` — it never ends a holder either), and both reach it
/// through ONE policy, `runtime::HolderPolicy::Preserve`, which is what
/// the worker makes of `--keep-holder`.
fn post_swap_step(plan: &HolderUpgradePlan, restart_holder: bool) -> (PostSwapStep, Option<String>) {
    match plan.decision {
        HolderUpgradeDecision::Restart if !restart_holder => (
            PostSwapStep::LeaveAsIs,
            Some(restart_not_asked_for(plan.target_holder.as_str())),
        ),
        HolderUpgradeDecision::Restart => (PostSwapStep::Restart, None),
        HolderUpgradeDecision::Keep | HolderUpgradeDecision::Nothing => (PostSwapStep::Takeover, None),
        HolderUpgradeDecision::KeepAndLeaveTransport => (PostSwapStep::LeaveAsIs, None),
    }
}

/// What the user is told when the installed binary wants the running holder
/// restarted and `--restart-holder` was not given ([`post_swap_step`]).
fn restart_not_asked_for(target_holder: &str) -> String {
    format!(
        "[self-update] the installed omtc (HOLDER {target_holder}) wants the running pty-holder \
         restarted. --restart-holder was not given, so it was NOT restarted: ending the \
         sessions in it is your call. Nothing was changed — the holder and the transport stay \
         as they are. When you are ready, run `omtc upgrade --restart-holder` (with nothing \
         left to upgrade it says how to restart) or `omtc restart`; either ends the sessions \
         open at the time."
    )
}

/// What `omtc upgrade` starts to move a running transport to the installed
/// binary, by `step` ([`post_swap_step`]); `None` when it starts no
/// takeover. Always with `--keep-holder`: the upgrade starts no takeover
/// of any other kind (`cmd_takeover` hands the flag on to its worker).
fn takeover_arguments(step: PostSwapStep) -> Option<&'static [&'static str]> {
    match step {
        PostSwapStep::Takeover => Some(&["takeover", crate::cmd_takeover::KEEP_HOLDER_FLAG]),
        PostSwapStep::Restart | PostSwapStep::LeaveAsIs => None,
    }
}

#[cfg(test)]
mod holder_upgrade_tests;
