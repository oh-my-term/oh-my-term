//! Top-level lifecycle commands (`start` / `stop` / `takeover` / `restart`
//! / `status`) and `help`.
//!
//! The legacy `terminal daemon|start|takeover` group was removed in 3.43.0:
//! cron/launchd/scheduled-task entries are migrated to `omtc start` by the
//! upgrade flow, and the process matchers still recognize the old argv
//! shapes for the one-shot upgrade window (see `runtime.rs`).

use crate::cli_util::has_flag;

// ---------------------------------------------------------------------------
// start
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartDecision {
    /// Nothing runs: the transport starts in the foreground. The holder is
    /// only ever probed there — one that answers is used, one that may
    /// still own sessions is left as it is, and only when none is left is
    /// one started (`runtime::HolderPolicy::Preserve`).
    RunForeground,
    AlreadyRunning(u32),
    /// A transport runs but needs recovery: it is taken over — keeping the
    /// holder (`--keep-holder`), whatever its standing.
    TakeoverRunning(u32),
    /// A transport runs and the holder it uses is one this build must not
    /// take it over for: `LeftAlone` (the upgrade left BOTH on the previous
    /// omtc), or `Unverified` (whether the holder can be used cannot be
    /// told) — the recovery leaves both alone, nothing is changed.
    LeftAlone(u32),
}

use crate::runtime::HolderStanding;

/// Pure kernel of the autostart recovery's decision (issue #16, codex
/// rounds 7 and 8). The recovery runs from cron, from launchd, from a
/// scheduled task — nobody is there to ask — so it NEVER ends a holder:
/// ending the sessions in one is the user's `omtc restart` (or the
/// `--restart-holder` of an upgrade they ran). What the standing decides
/// is only whether a running transport may be taken over for the holder it
/// uses, and what the user is told; it is re-derived from the records on
/// every run ([`HolderStanding`]) and depends on nothing the upgrade
/// process left behind:
///
/// * no holder, or one this build can use (`Absent`/`Current`/`Kept`): a
///   transport that is not healthy is taken over, keeping the holder; none
///   at all starts in the foreground. A transport of THIS build with no
///   holder is healthy: the holder exits on its own after a normal idle
///   period, and taking the transport over for that would churn it on every
///   periodic autostart (launchd KeepAlive). Only a transport whose version
///   stamp is stale is taken over while the holder is absent — that one may
///   still host ACP itself;
/// * a holder this build left alone with its transport (`LeftAlone`), or
///   one it cannot tell about (`Unverified`): the running transport is
///   left alone too, even when its version stamp is the previous omtc's —
///   moving it over is exactly what was not promised, or not known to be
///   safe.
///
/// `holder_answers`: the holder's endpoint answered — NOT whether its
/// record could be read. A holder whose record went unreadable is still
/// serving the transport that uses it; judged "not ready" on its record,
/// it had the transport taken over again every minute.
pub(crate) fn start_decision(
    running_pid: Option<u32>,
    holder_answers: bool,
    runtime_version_matches: bool,
    standing: HolderStanding,
) -> StartDecision {
    match running_pid {
        None => StartDecision::RunForeground,
        Some(pid)
            if runtime_version_matches
                && (holder_answers || standing == HolderStanding::Absent) =>
        {
            StartDecision::AlreadyRunning(pid)
        }
        Some(pid)
            if matches!(
                standing,
                HolderStanding::LeftAlone | HolderStanding::Unverified
            ) =>
        {
            StartDecision::LeftAlone(pid)
        }
        Some(pid) => StartDecision::TakeoverRunning(pid),
    }
}

/// `omtc start` — the autostart entry point. Idempotent: healthy transport
/// → no-op; runtime recovery needed → takeover; nothing running → run the
/// transport in the foreground (this is what cron/launchd/schtasks exec).
pub(crate) async fn cmd_start(args: &[String]) {
    let explicit_direct = match direct_listen_address(args) {
        Ok(address) => address,
        Err(error) => {
            eprintln!("omtc start: {error}");
            std::process::exit(2);
        }
    };
    let explicit_authorized_keys = match args.iter().position(|arg| arg == "--authorized-keys") {
        Some(index) => match args.get(index + 1).filter(|path| !path.is_empty() && !path.starts_with("--")) {
            Some(path) if explicit_direct.is_some() && std::path::Path::new(path).is_absolute() => {
                Some(std::path::PathBuf::from(path))
            }
            _ => {
                eprintln!("omtc start: --authorized-keys requires --direct and an absolute file path");
                std::process::exit(2);
            }
        },
        None => None,
    };
    if args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--network-server" | "--network-name" | "--network-device-name" | "--network-token"
        ) || arg.starts_with("--network-server=")
            || arg.starts_with("--network-name=")
            || arg.starts_with("--network-device-name=")
            || arg.starts_with("--network-token=")
    }) {
        eprintln!(
            "omtc start: legacy Device Network flags (--network-*) were removed in v5.2.0.\n\
             Migrate to native Tailscale DERP/P2P with: omtc mode tailscale --derp <url>"
        );
        std::process::exit(2);
    }
    let explicit_relay = has_flag(args, "--device-relay");
    let explicit_device_flags = explicit_direct.is_some() || explicit_relay;

    // When no explicit mode flags were passed (normal `omtc start` / autostart),
    // resolve the persisted operating mode from `client.conf` + `device-catalog-owner`.
    // When explicit `--direct` / `--device-relay` flags are passed, still honor any
    // saved `tailscale_derp_servers` from `client.conf` (e.g. written by `install-v3.sh`
    // via `OMT_DERP_URL`) instead of silently dropping them.
    let (direct, relay, tailscale_derp, authorized_keys) = if explicit_device_flags {
        let path = omtc_lib::config::ClientConfig::default_config_path();
        let saved_derp = omtc_lib::config::ClientConfig::load_or_absent(&path)
            .ok()
            .and_then(|cfg| cfg.parsed_tailscale_derp_servers().ok())
            .unwrap_or_default();
        (explicit_direct, explicit_relay, saved_derp, explicit_authorized_keys)
    } else {
        let path = omtc_lib::config::ClientConfig::default_config_path();
        match omtc_lib::config::ClientConfig::load_or_absent(&path)
            .and_then(|cfg| crate::launch::resolve_launch_from_config(&cfg))
        {
            Ok(crate::launch::LaunchMode::Device {
                direct,
                relay,
                tailscale_derp,
                authorized_keys,
            }) => (direct, relay, tailscale_derp, authorized_keys),
            Ok(crate::launch::LaunchMode::LegacyOmts) => (None, false, Vec::new(), None),
            Err(error) => {
                eprintln!("omtc start: {error}");
                std::process::exit(1);
            }
        }
    };
    let has_device_mode =
        direct.is_some() || relay || !tailscale_derp.is_empty();
    if cfg!(windows) {
        // Before the slot bootstrap copies the slot and pre-writes
        // worker.pid, a transport state that cannot be judged stops the
        // start (issue #16, codex round 11, finding 5): the launcher used
        // to copy and register first, and the worker it started then
        // refused in the Unverifiable branch — leaving the record and the
        // slot behind. This is read-only; the same assessment runs again
        // below in the worker.
        if let crate::runtime::TransportHeal::Unverifiable { pid, why } =
            crate::runtime::assess_transport_state()
        {
            let named = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
            eprintln!(
                "Transport state unknown{named}: {why}. Nothing was started, ended or removed \
                 — it may be a transport whose record would be overwritten. Run `omtc status` \
                 once that can be read."
            );
            return;
        }
        // The transport entry must run from the omtc-run slot on Windows so
        // the slot bootstrap's pid-file sequencing stays coherent
        // (gitea#29: the bootstrap runs in-process, no launcher binary).
        crate::launcher_gate::ensure_launched(if has_device_mode { args } else { &[] });
    }
    // Issue #12: the pid file can be lost under a LIVE transport (a
    // takeover race deletes it while the survivor keeps running). Resolve
    // the real process state first: one survivor → re-register the file and
    // carry on as if it had never been lost (start stays idempotent instead
    // of stacking a second transport); several survivors → takeover-race
    // debris, swept before the foreground run.
    let running_pid = match crate::runtime::assess_transport_state() {
        crate::runtime::TransportHeal::Tracked(pid) => Some(pid),
        crate::runtime::TransportHeal::Reregister(pid) => {
            use crate::runtime::ReregisterOutcome;
            match crate::runtime::reregister_lost_pid_file(pid) {
                ReregisterOutcome::Registered => {
                    println!(
                        "Transport running (pid {pid}); its pid file was lost — re-registered"
                    );
                    Some(pid)
                }
                // A live transport owns the file now (a concurrent takeover
                // or start claim won the create) — decide about THEM, never
                // spawn next to them.
                ReregisterOutcome::OwnerAppeared(owner) => Some(owner),
                // The survivor exited (or never passed the registration
                // grace) — fall through; the claim guard closes the spawn
                // race.
                ReregisterOutcome::CandidateGone => None,
                ReregisterOutcome::WriteFailed(e) => {
                    eprintln!("warning: could not re-register the lost pid file: {e}");
                    // A failed registration ends THIS start (issue #16, r14
                    // review, finding 5). The old code re-scanned and went
                    // on when the scan looked empty — but the scan folds a
                    // listing failure (or a candidate whose environment
                    // cannot be read) into an empty set, so a survivor it
                    // could not see let the claim reclaim the record and
                    // start a second transport next to it. Retrying is the
                    // next `omtc start`, whose first scan is the only
                    // evidence there is.
                    eprintln!(
                        "No transport was started: the lost pid file could not be re-registered \
                         and this start does not go on to claim the slot. Run `omtc status` and \
                         retry."
                    );
                    return;
                }
            }
        }
        crate::runtime::TransportHeal::Sweep(pids) => {
            println!(
                "{} untracked transports running with no pid file (takeover-race debris) — \
                 sweeping them before start",
                pids.len()
            );
            // Bounded to the ASSESSED pids, each re-verified at kill time:
            // a takeover registering after the assessment can never enter
            // the sweep set. The sweep must leave NO possible old transport
            // behind (issue #16, codex round 13, finding 3): a live
            // candidate this build does not end by, one whose line cannot
            // be read, or one that survives the wait means a transport may
            // still be running without a record — starting a second one
            // next to it is exactly what the heal exists to prevent.
            let sweep = crate::runtime::kill_transport_pids(&pids);
            if let Some(reason) = sweep.start_refusal() {
                eprintln!("{reason}");
                return;
            }
            None
        }
        crate::runtime::TransportHeal::Unverifiable { pid, why } => {
            let named = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
            eprintln!(
                "Transport state unknown{named}: {why}. Nothing was started, ended or removed \
                 — it may be a transport whose record would be overwritten. Run `omtc status` \
                 once that can be read."
            );
            return;
        }
        crate::runtime::TransportHeal::NoneRunning => None,
    };
    // What this build owes the running holder (issue #16, codex rounds 7
    // and 8): decided afresh from the records on every run, never read off
    // the upgrade that kept it — see `start_decision`. Whether the holder
    // answers is asked of its endpoint, not of its record.
    let standing = crate::runtime::running_holder_standing();
    match start_decision(
        running_pid,
        crate::runtime::holder_endpoint_answers(),
        crate::runtime::daemon_runtime_version_matches_current(),
        standing,
    ) {
        StartDecision::AlreadyRunning(pid) => {
            println!("Transport already running (pid {pid}); nothing to do");
        }
        StartDecision::LeftAlone(pid) => {
            // The upgrade left this holder AND its transport on the previous
            // omtc (see `omtc status` for the holder's version): taking the
            // transport over would hand it to a build that cannot use the
            // holder. Nothing changes until the user restarts. The same for
            // a holder this build cannot tell about from its records
            // (issue #16, codex round 8).
            let why = if standing == HolderStanding::Unverified {
                "this omtc cannot tell from its records whether it can use the pty-holder"
            } else {
                "an upgrade kept the holder and its transport as they were"
            };
            // Which omtc the transport runs is not looked at here (issue #16,
            // codex round 9): this arm is reached for a holder whose IPC
            // does not answer as well, with the transport on this very build.
            println!(
                "Transport running (pid {pid}). The pty-holder it uses is one this omtc does \
                 not take over for ({why}; see `omtc status`), so nothing was changed. Run \
                 `omtc restart` when convenient — it ends the sessions open at that time."
            );

        }
        StartDecision::TakeoverRunning(pid) => {
            if explicit_device_flags {
                eprintln!(
                    "Transport already running (pid {pid}). Device mode flags require a fresh start (or use `omtc mode` to switch modes live).\n\
                     To view connectable addresses and TOFU fingerprint without stopping omtc, run `omtc tofu`."
                );
                std::process::exit(1);
            }
            println!(
                "Transport running (pid {pid}) but runtime recovery is needed; starting \
                 takeover. The pty-holder is kept: if it cannot be used, the takeover says so \
                 and changes nothing (`omtc restart` is what ends its sessions)."
            );
            // Keeping the holder is not a matter of the standing (issue #16,
            // codex round 8): the recovery never ends one, current or kept.
            let args = [crate::cmd_takeover::KEEP_HOLDER_FLAG.to_string()];
            crate::cmd_takeover::cmd_terminal_takeover(&args).await;
        }
        StartDecision::RunForeground => {
            if direct.is_some() || !tailscale_derp.is_empty() {
                let path = crate::runtime::pid_file_path();
                let state_dir = path.parent().expect("transport record has a parent");
                if let Err(error) = std::fs::create_dir_all(state_dir) {
                    eprintln!("omtc start: could not create {}: {error}", state_dir.display());
                    std::process::exit(1);
                }
            }
            // Close the decision→pidfile race BEFORE running: when two
            // `omtc start` invocations land in the same minute (boot cron
            // race), only one may run the foreground transport — the other
            // becomes a shadow whose stale reconciles mislabel live
            // sessions (see the lost-marking incident).
            if let Err(other) = crate::runtime::try_claim_transport_slot() {
                println!("Transport already starting (pid {other}); nothing to do");
                return;
            }
            if has_device_mode {
                if let Err(error) = crate::cmd_terminal::run_device_foreground(
                    direct,
                    relay,
                    tailscale_derp,
                    authorized_keys,
                )
                .await
                {
                    crate::runtime::remove_pid_file();
                    eprintln!("omtc start: {error}");
                    std::process::exit(1);
                }
                return;
            }
            // #28: `start --resumed` (re-exec'd by `omtc resume`) keeps the
            // holder-preserving behavior of the resume path.
            if args.iter().any(|a| a == "--resumed") {
                println!("Starting transport in the foreground (resumed; holder preserved)…");
                crate::cmd_terminal::run_terminal_foreground_resumed().await;
                return;
            }
            match standing {
                HolderStanding::Kept | HolderStanding::LeftAlone => println!(
                    "Starting transport in the foreground (Ctrl+C to stop); the pty-holder \
                     running is not of this omtc's version and is kept, sessions included — \
                     see `omtc status`."
                ),
                HolderStanding::Unverified => println!(
                    "Starting transport in the foreground (Ctrl+C to stop); whether a \
                     pty-holder is still running could not be told from its record — none is \
                     ended, and nothing is started next to one that may still hold sessions."
                ),
                HolderStanding::Absent | HolderStanding::Current => {
                    println!("Starting transport in the foreground (Ctrl+C to stop)…")
                }
            }
            // The recovery keeps the holder whatever its standing: the
            // transport only probes it, at its start and on every
            // reconnect (`runtime::HolderPolicy::Preserve`).
            crate::cmd_terminal::run_terminal_foreground(false, true).await;
        }
    }
}

fn direct_listen_address(args: &[String]) -> Result<Option<crate::launch::DirectListenConfig>, String> {
    let mut direct = false;
    let mut listen = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--direct" => direct = true,
            "--listen" => {
                let value = args.next().ok_or("--listen requires an IP address and port")?;
                let address: std::net::SocketAddr = value.parse()
                    .map_err(|_| "--listen requires an IP address and nonzero port")?;
                if address.port() == 0 || listen.replace(address).is_some() {
                    return Err("specify one --listen address with a nonzero port".into());
                }
            }
            "--identity" => { args.next(); }
            _ => {}
        }
    }
    if direct {
        Ok(Some(match listen {
            Some(address) => crate::launch::DirectListenConfig { address, auto_bump: false },
            None => crate::launch::DirectListenConfig {
                address: (std::net::Ipv6Addr::UNSPECIFIED, omt_common::models::DEFAULT_DIRECT_PORT).into(),
                auto_bump: true,
            },
        }))
    } else if listen.is_some() {
        Err("--listen requires --direct".into())
    } else {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// stop / takeover / restart
// ---------------------------------------------------------------------------

/// `omtc stop` — stop the transport AND the pty-holder. Live terminal
/// sessions are terminated; requires confirmation unless `-y`.
pub(crate) fn cmd_stop(args: &[String]) {
    if !confirm_or_yes(
        args,
        "omtc stop",
        "terminate ALL live terminal sessions, interrupt Agent tasks and stop the transport",
    ) {
        return;
    }
    crate::daemon_ctl::cmd_daemon_kill(true);
}

/// `omtc takeover` — replace the transport while the pty-holder (and every
/// live session) stays running. The session-preserving restart.
pub(crate) async fn cmd_takeover(args: &[String]) {
    crate::cmd_takeover::cmd_terminal_takeover(args).await;
}

/// `omtc restart` — full restart: transport AND holder recycled; sessions
/// are lost. Requires confirmation unless `-y`. Use `omtc takeover` to keep
/// sessions.
/// #28 `omtc resume` — bring a parked agent back AFTER its account was
/// reactivated (or when the user just wants to try again): probe the
/// holder WITHOUT killing it (locally running sessions are preserved —
/// the whole point of resume vs restart), clear the stop marker, then
/// re-exec as `omtc start --resumed` so the process argv keeps the
/// shape the per-minute autostart cron recognizes (a bare `resume`
/// argv would look "not running" to it and spawn a shadow transport).
pub(crate) fn cmd_resume() {
    let marker = omtc_lib::ws::TerminalClient::read_inactive_exit_marker();
    match marker.as_deref() {
        Some(code) => println!("clearing inactive-exit marker (was: {code})"),
        None => println!("no inactive-exit marker found; starting anyway"),
    }
    // Probe first: on failure the marker must stay (or reappear) so the
    // autostart gate keeps holding.
    if let Err(e) = crate::runtime::probe_holder_safely() {
        eprintln!("{e}");
        if let Some(code) = marker.as_deref() {
            let _ = omtc_lib::ws::TerminalClient::write_inactive_exit_marker(code);
        }
        std::process::exit(1);
    }
    omtc_lib::ws::TerminalClient::clear_inactive_exit_marker();
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("start").arg("--resumed");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("resume: re-exec failed: {err}");
        std::process::exit(1);
    }
    #[cfg(windows)]
    {
        let status = cmd.status().expect("spawn resumed start");
        std::process::exit(status.code().unwrap_or(0));
    }
}

pub(crate) fn cmd_restart(args: &[String]) {
    if !confirm_or_yes(
        args,
        "omtc restart",
        "restart omtc-holder — ALL live terminal sessions will be LOST and Agent tasks interrupted (use `omtc takeover --keep-holder` for compatible upgrades)",
    ) {
        return;
    }
    crate::daemon_ctl::cmd_daemon_restart();
}

/// Interactive guard for destructive commands. `-y`/`--yes` skips; a TTY
/// (or piped stdin) defaults to N. Refuses when there is no stdin at all —
/// scripts must pass `-y` explicitly.
fn confirm_or_yes(args: &[String], command: &str, consequence: &str) -> bool {
    if has_flag(args, "-y") || has_flag(args, "--yes") {
        return true;
    }
    print!("{command} will {consequence}.\nContinue? [y/N] ");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) => {
            eprintln!("no input (not a TTY?) — aborted. Pass -y to skip confirmation.");
            false
        }
        Ok(_) => {
            let ok =
                line.trim().eq_ignore_ascii_case("y") || line.trim().eq_ignore_ascii_case("yes");
            if !ok {
                println!("Aborted.");
            }
            ok
        }
        Err(e) => {
            eprintln!("cannot read confirmation ({e}) — aborted. Pass -y to skip confirmation.");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_status() {
    println!("client version: {}", crate::current_client_version());

    // Which omts this device is registered with (issue #178 R1) — the same
    // server every transport connection and token handoff goes to.
    match omtc_lib::config::ClientConfig::load_or_absent(
        &omtc_lib::config::ClientConfig::default_config_path(),
    ) {
        Ok(cfg) => {
            println!("configured mode: {}", crate::cmd_mode::describe_mode(&cfg));
            if !cfg.server_url_cache.is_empty() {
                println!("registered server: {}", cfg.server_url_cache);
            } else {
                println!("registered server: (not registered)");
            }
            // Diagnostic for identity drift: a mismatch against what the
            // browser pinned shows up as a rotation ceremony on next connect.
            match cfg.identity_fp.as_deref() {
                Some(fp) => println!("last identity fingerprint: {fp}"),
                None => println!("last identity fingerprint: (no transport run yet)"),
            }
        }
        Err(_) => println!("registered server: (not registered)"),
    }
    crate::cmd_mode::print_pending_deregister_notice();

    crate::daemon_ctl::cmd_daemon_list();

    match crate::runtime::daemon_runtime_version_matches_current() {
        true => println!("runtime version: matches current binary"),
        false if crate::runtime::runtime_version_file_exists() => {
            println!("runtime version: stale (running transport predates this binary)")
        }
        false => println!("runtime version: not stamped (no transport has run from this binary)"),
    }

    match crate::autostart::status() {
        Ok(text) => println!("autostart:\n{}", text),
        Err(e) => println!("autostart: unknown ({})", e),
    }

    if let Ok((listen, _, _, _, yaml)) = crate::cmd_tofu_code::build_direct_yaml(None).await {
        if let Some(addr) = listen {
            println!("active direct listener: {addr}");
        }
        println!("\n# Paste into omta (+ Device -> Direct):");
        print!("{yaml}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::HolderStanding;
    use crate::cli_help::{help_text, print_usage_str};

    #[test]
    fn start_decision_matrix() {
        let baseline = HolderStanding::Current;
        assert_eq!(
            start_decision(Some(1234), true, true, baseline),
            StartDecision::AlreadyRunning(1234)
        );
        assert_eq!(
            start_decision(None, true, true, baseline),
            StartDecision::RunForeground
        );
        assert_eq!(
            start_decision(Some(1234), false, true, baseline),
            StartDecision::TakeoverRunning(1234)
        );
        assert_eq!(
            start_decision(Some(1234), true, false, baseline),
            StartDecision::TakeoverRunning(1234)
        );
        // A same-version transport whose holder normally exited while idle:
        // the holder is absent, but the transport is healthy and nothing
        // needs recovering.
        assert_eq!(
            start_decision(Some(1234), false, true, HolderStanding::Absent),
            StartDecision::AlreadyRunning(1234)
        );
        // A stale transport with no holder is still taken over: it may be
        // the previous omtc and host ACP itself without a holder.
        assert_eq!(
            start_decision(Some(1234), false, false, HolderStanding::Absent),
            StartDecision::TakeoverRunning(1234)
        );
    }

    /// issue #16, codex round 7 (P1): the autostart recovery — `omtc
    /// start`, every minute — re-derives from the records what the upgrade
    /// promised the running holder, so that the promise does not depend on
    /// anything the upgrade process left behind. Before: any holder, any
    /// version → an ORDINARY takeover as soon as the transport's version
    /// stamp was the previous omtc's or the holder's IPC did not answer —
    /// the very situation after a default upgrade — and the ordinary
    /// takeover's ensure recycles a holder that lost its listener.
    ///
    /// issue #16, codex round 8 (P1): the promise no longer depends on the
    /// standing at all. `Current` used to get the ORDINARY takeover again
    /// on the next minute, and a record that could not be read turned any
    /// holder into `Absent` — an ordinary foreground start, whose first
    /// step is the orphan sweep. The recovery now keeps every holder it
    /// finds, keeps a transport off a holder it cannot tell about, and
    /// asks the ENDPOINT whether the holder answers.
    #[test]
    fn the_recovery_keeps_a_holder_the_upgrade_kept() {
        use crate::runtime::HolderPresence::{None as NoHolder, Running, Unverifiable};
        use crate::runtime::running_holder_standing_from as standing_of;
        use omt_common::version::HOLDER;

        // The standing, from the records. A holder is running in every
        // case but the first two.
        assert_eq!(standing_of(NoHolder, Some("1.9.11")), HolderStanding::Absent, "no holder: a stale version file says nothing");
        assert_eq!(standing_of(NoHolder, None), HolderStanding::Absent);
        assert_eq!(standing_of(Running(7), Some(HOLDER)), HolderStanding::Current, "this build's holder");
        assert_eq!(standing_of(Running(7), Some("9.9.9")), HolderStanding::Current, "newer: nothing owed either");
        assert_eq!(standing_of(Running(7), Some("1.9.11")), HolderStanding::Kept, "the previous line: kept, usable");
        assert_eq!(standing_of(Running(7), Some("1.9.10")), HolderStanding::LeftAlone, "below the floor: kept with its transport");
        assert_eq!(standing_of(Running(7), None), HolderStanding::LeftAlone, "no version record: kept with its transport");
        assert_eq!(standing_of(Running(7), Some("1.10")), HolderStanding::LeftAlone, "not X.Y.Z: same");
        // Evidence missing is not "no holder" (codex round 8): whatever
        // the version file says, it vouches for no process that was seen.
        for recorded in [None, Some(HOLDER), Some("1.9.11"), Some("who knows")] {
            assert_eq!(
                standing_of(Unverifiable, recorded),
                HolderStanding::Unverified,
                "recorded={recorded:?}: the record does not say whether a holder is running"
            );
        }

        // Every standing × every transport state. `answers`: the holder's
        // endpoint answered; `current`: the transport's version stamp is
        // this build's.
        let run = |pid, answers, current, standing| start_decision(pid, answers, current, standing);
        let taken_over = StartDecision::TakeoverRunning(7);
        // A holder this build can use — none, its own, or a kept older one:
        // the transport moves over (keeping it), and with none at all the
        // foreground start keeps whatever it finds. A holder that exited
        // normally while idle (Absent) leaves a healthy same-version
        // transport alone: only a stale stamp is taken over then, because
        // that transport may still host ACP without a holder.
        for standing in [HolderStanding::Absent, HolderStanding::Current, HolderStanding::Kept] {
            assert_eq!(run(None, true, true, standing), StartDecision::RunForeground, "{standing:?}: nothing runs");
            assert_eq!(run(Some(7), true, true, standing), StartDecision::AlreadyRunning(7), "{standing:?}: healthy, nothing to do");
            assert_eq!(run(Some(7), true, false, standing), taken_over, "{standing:?}: old version stamp — the takeover keeps the holder");
            if standing == HolderStanding::Absent {
                assert_eq!(
                    run(Some(7), false, true, standing),
                    StartDecision::AlreadyRunning(7),
                    "{standing:?}: holder exited while idle — healthy, no takeover"
                );
            } else {
                // issue #16, codex round 8 (P1): the Current holder that lost
                // its listener, one minute after the upgrade. This used to be
                // the ORDINARY takeover, whose ensure ends a holder that is
                // verifiably this installation's and has no endpoint — its
                // sessions with it.
                assert_eq!(run(Some(7), false, true, standing), taken_over, "{standing:?}: the endpoint does not answer — kept all the same");
            }
            assert_eq!(run(Some(7), false, false, standing), taken_over, "{standing:?}: kept all the same");
        }
        // A holder LEFT ALONE with its transport (TooOld / Unknown), or one
        // this build cannot tell about: the transport stays on the previous
        // omtc, whatever its stamp says.
        for standing in [HolderStanding::LeftAlone, HolderStanding::Unverified] {
            assert_eq!(run(None, true, true, standing), StartDecision::RunForeground, "{standing:?}: no transport at all");
            assert_eq!(run(Some(7), true, true, standing), StartDecision::AlreadyRunning(7));
            for (answers, current) in [(true, false), (false, true), (false, false)] {
                assert_eq!(
                    run(Some(7), answers, current, standing),
                    StartDecision::LeftAlone(7),
                    "{standing:?} answers={answers} current={current}: nothing is taken over"
                );
            }
        }

        // …and `omtc start` acts on it: every takeover it starts keeps the
        // holder, the foreground start keeps it too, a transport left alone
        // is not taken over at all, and "does the holder answer" is asked
        // of the endpoint, never of the record.
        let src = include_str!("cmd_lifecycle.rs");
        let production = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let body = production
            .split("pub(crate) async fn cmd_start(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("cmd_start is in this file");
        for part in [
            "crate::runtime::running_holder_standing()",
            "start_decision(\n        running_pid,",
            "crate::runtime::holder_endpoint_answers()",
            "        standing,\n    )",
            "StartDecision::LeftAlone(pid)",
            "StartDecision::TakeoverRunning(pid) => {",
            "let args = [crate::cmd_takeover::KEEP_HOLDER_FLAG.to_string()];",
            "crate::cmd_takeover::cmd_terminal_takeover(&args).await",
            "StartDecision::RunForeground => {",
            "crate::cmd_terminal::run_terminal_foreground(false, true).await",
        ] {
            assert!(body.contains(part), "{part:?} is missing from cmd_start: {body}");
        }
        assert!(
            !body.contains("cmd_terminal_takeover(&[])"),
            "no takeover is started without keeping the holder: {body}"
        );
        assert!(
            !body.contains("daemon_holder_runtime_ready()"),
            "whether the holder answers is not read off its record: {body}"
        );
        // The transport those two start with keeps the holder at its start
        // and on every reconnect — the policy both entries select.
        assert_eq!(
            crate::runtime::HolderPolicy::for_start(false, true),
            crate::runtime::HolderPolicy::Preserve,
            "the foreground start the recovery makes keeps the holder"
        );
        assert_eq!(
            crate::runtime::HolderPolicy::for_start(false, false),
            crate::runtime::HolderPolicy::Ensure,
            "a start that was not told to keep it does not: the user's own `omtc takeover`"
        );
    }

    /// issue #16, r14 review (finding 5): a failed re-registration ends this
    /// start. The old re-scan could read a scan failure as "no survivor",
    /// and the claim then started a second transport next to one it could
    /// not see. Nothing in `cmd_start` may run after `WriteFailed` except
    /// the report and a return: no re-scan, no claim, no spawn.
    #[test]
    fn a_failed_reregistration_ends_the_start_without_a_re_scan() {
        let src = include_str!("cmd_lifecycle.rs");
        let production = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let body = production
            .split("pub(crate) async fn cmd_start(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("cmd_start is in this file");
        let failed = body
            .find("ReregisterOutcome::WriteFailed(e)")
            .expect("cmd_start handles a failed registration");
        let arm = &body[failed..];
        let return_at = arm.find("return;").expect("the failed registration returns");
        assert!(
            !arm[..return_at].contains("assess_transport_state")
                && !arm[..return_at].contains("reregister_lost_pid_file"),
            "no re-scan or second registration between the failure and the return: {arm}"
        );
        assert!(
            !body.contains("transport_after_failed_reregistration"),
            "the re-scan gate is gone: {body}"
        );
        assert!(
            body.find("ReregisterOutcome::WriteFailed(e)").unwrap()
                < body.find("try_claim_transport_slot()").unwrap(),
            "the return comes before the claim"
        );
    }

    /// issue #16, codex round 13 (finding 3): the sweep's answer gates the
    /// foreground start. A sweep that kept a live candidate (or could not
    /// judge one, or saw it survive) stops this run before the claim, so no
    /// second transport is started without a record.
    #[test]
    fn a_sweep_that_cannot_clear_the_old_transports_stops_the_start() {
        let src = include_str!("cmd_lifecycle.rs");
        let production = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let body = production
            .split("pub(crate) async fn cmd_start(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("cmd_start is in this file");
        assert!(
            body.contains("let sweep = crate::runtime::kill_transport_pids(&pids);"),
            "the sweep's outcome is kept: {body}"
        );
        let check = body
            .find("sweep.start_refusal()")
            .expect("the sweep's answer gates the start");
        assert!(
            body[check..].contains("return;"),
            "an unconfirmed sweep returns before the claim and the foreground start: {body}"
        );
        assert!(
            check < body.find("crate::runtime::try_claim_transport_slot()").unwrap(),
            "the sweep answer is read before the slot is claimed: {body}"
        );
    }

    #[test]
    fn usage_lists_everyday_commands() {
        let usage = print_usage_str();
        for cmd in [
            "start", "stop", "takeover", "restart", "resume", "status", "ls", "attach", "upgrade",
            "version",
        ] {
            assert!(usage.contains(cmd), "usage must list '{cmd}'");
        }
        // The removed legacy group must not be advertised.
        assert!(
            !usage.contains("terminal daemon"),
            "legacy group must not appear in usage"
        );
    }

    #[test]
    fn help_table_covers_every_advertised_command() {
        for line in print_usage_str().lines().filter(|line| line.starts_with("  ")) {
            let cmd = line.split_whitespace().next().unwrap();
            assert!(help_text(cmd).is_some(), "help text missing for '{cmd}'");
        }
        for alias in ["ts", "force-self-update", "tofu-code"] {
            assert!(help_text(alias).is_some());
        }
        assert!(help_text("bogus").is_none());
    }
}
