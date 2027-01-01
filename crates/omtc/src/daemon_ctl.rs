use std::path::Path;

use omtc_lib::holder;

use crate::cli_util::{original_exe_path, write_stderr_line, write_stdout_line};
use crate::detached_spawn::spawn_detached;
use crate::runtime::{
    EndResult, RestartTarget, Role, SnapshotLook, TransportHeal, assess_transport_state,
    clear_stale_holder_records_after_restart, holder_look,
    is_holder_running,
    kill_orphan_daemons, kill_orphan_holders, pid_file_path, read_pid_file,
    remove_pid_file_forced, remove_runtime_version_file, settle_the_holder_record,
    sweep_stale_slot_worker, wait_daemon_ready_for_version,
};

// Daemon background start / list / kill / restart

/// Protect holder-recycling commands (`omtc restart`, `omtc upgrade --restart-holder`)
/// when executed inside an OMT terminal session owned by the pty-holder being stopped:
/// 1. Ignore `SIGHUP` and `SIGPIPE` so closing the controlling PTY master (or a closed
///    downstream pipe) does not terminate the command before spawning the replacement daemon.
/// 2. Best-effort `setsid()`: when not already a process-group leader (e.g. non-job-control
///    subshell sharing the session leader's PGID), detach into a new session/process group so
///    the holder's `kill(-pgid, SIGTERM/SIGKILL)` cannot kill this command either.
pub(crate) fn detach_from_holder_lifecycle() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let _ = libc::setsid();
    }
}

/// Spawn `omtc start` detached. Since gitea#29 this is uniform: on Unix the
/// child runs the transport in the foreground; on Windows `omtc start`
/// bootstraps the omtc-run slot itself (the retired omtc-launcher binary no
/// longer sits in the middle).
pub(crate) fn start_daemon_background() {
    let exe = match original_exe_path() {
        Ok(e) => e,
        Err(e) => {
            write_stderr_line(format_args!("error: {e}"));
            std::process::exit(1);
        }
    };
    start_daemon_background_with_exec(&exe);
}

pub(crate) fn start_daemon_background_with_exec(exe: &Path) {
    if let Err(e) = try_start_daemon_background_with_exec(exe) {
        write_stderr_line(format_args!("error starting daemon: {e}"));
        std::process::exit(1);
    }
}

/// [`start_daemon_background_with_exec`] with the spawn's failure RETURNED
/// instead of exiting (issue #16, codex round 11, finding 6): the upgrade's
/// restart has already ended roles by the time it starts the replacement,
/// and a failure has to carry the list of what it ended. A bare `exit(1)`
/// here threw that away.
pub(crate) fn try_start_daemon_background_with_exec(exe: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if crate::autostart::try_start_via_user_launch_agent(exe) {
        write_stdout_line("Terminal daemon start requested via macOS LaunchAgent");
        return Ok(());
    }
    match spawn_detached(&exe.to_string_lossy(), &["start"]) {
        Ok(pid) => {
            if cfg!(windows) {
                // The spawned process is the bootstrap: it hands off to the
                // omtc-run slot worker and exits, so this pid is NOT the
                // daemon's (win incident: claiming a daemon had started when
                // the handoff later failed silently).
                write_stdout_line(format_args!(
                    "Daemon start requested via omtc-run slot (bootstrap pid {pid})"
                ));
            } else {
                write_stdout_line(format_args!("Terminal daemon started (pid {pid})"));
            }
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn cmd_daemon_list() {
    report_status(assess_transport_state());
}

/// The status body: every word here is a REPORT (issue #16, codex round
/// 10, finding 7). `omtc status` used to re-register a lost transport pid
/// file — writing on a command the user ran to LOOK, and racing whatever
/// `omtc start` was doing at that moment. Re-registration stays with
/// `omtc start`, which the user asked to change things.
fn report_status(heal: TransportHeal) {
    if let Some(pid) = is_holder_running() {
        // issue #16, old-holder compatibility: upgrades leave an older
        // holder running (its sessions are the user's) — say so here, where
        // the user looks.
        match holder_age_note(crate::runtime::recorded_holder_version().as_deref()) {
            Some(note) => println!("PTY holder running (pid {pid}); {note}"),
            None => println!("PTY holder running (pid {pid})"),
        }
    } else {
        // No holder is verifiably running. What the record says is reported
        // as it is — and NOTHING is removed: `omtc status` only reports
        // (issue #16, codex round 9, P1). It used to clear a record that
        // named a process certainly gone, by path, after the read — and a
        // holder that registered in between lost its record to a command
        // the user ran to LOOK. A stale record needs no clearing: the next
        // start judges it by the process it names, the next holder
        // overwrites it.
        let record = crate::runtime::holder_record();
        println!("{}", holder_record_line(record, crate::runtime::recorded_holder_version().as_deref()));
    }

    // Issue #12: the pid file can be lost under a LIVE transport (takeover
    // race) — the real process state is reported, not the file alone. The
    // file is NOT written back here (issue #16, codex round 10, finding 7):
    // re-registration belongs to `omtc start`.
    match heal {
        TransportHeal::Tracked(pid) => println!("Transport running (pid {})", pid),
        TransportHeal::Reregister(pid) => println!(
            "Transport running (pid {pid}; its pid file was lost — `omtc start` \
             re-registers it)"
        ),
        TransportHeal::Unverifiable { pid, why } => {
            let named = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
            println!(
                "Transport state unknown{named}: {why}. Nothing was read as a transport, and \
                 nothing will be removed or re-registered here."
            );
        }
        TransportHeal::Sweep(pids) => println!(
            "Transport tracking lost: {} live transports, no pid file (takeover-race debris); \
             `omtc stop` sweeps them, then `omtc start` starts one clean instance",
            pids.len()
        ),
        TransportHeal::NoneRunning => {
            // Reported, never removed (as above).
            match read_pid_file(&pid_file_path()) {
                Some(p) => println!("Transport not running (stale pid file, was {p})"),
                None => println!("Transport not running"),
            }
        }
    }
}

/// Look at the transport's record and end exactly the process it named
/// (issue #16, r14 review, finding 2): the snapshot from the look is what
/// is re-verified and pinned, not a number re-read after the first end. The
/// record is settled only after the termination is CONFIRMED; a refusal, an
/// unconfirmed exit, or a record that changed hands leaves the record where
/// it is and stops the caller before the holder or a spawn is touched.
pub(crate) fn look_and_end_tracked_transport(
    terminate: impl FnOnce(&crate::runtime::ProcessSnapshot) -> Result<crate::runtime::EndResult, String>,
) -> Result<Option<crate::runtime::ProcessSnapshot>, String> {
    use crate::runtime::{EndResult, SnapshotLook};
    match crate::runtime::daemon_termination_look() {
        SnapshotLook::Absent => Ok(None),
        SnapshotLook::Unknown(why) => Err(format!(
            "transport state unknown: {why}. Nothing was ended or removed — its record was \
             left in place. Run `omtc status` and decide from there."
        )),
        SnapshotLook::Running(snapshot) => {
            match crate::runtime::end_transport_if_authorized(&snapshot, terminate)? {
                EndResult::StillThere => {
                    return Err(format!(
                        "transport (pid {}) was not confirmed gone; its record was left in \
                         place and nothing further was done. Run `omtc status` and decide \
                         from there",
                        snapshot.pid
                    ))
                }
                // Ended by this command, or already gone: the record may be
                // settled, but only while it still names that process.
                EndResult::Ended | EndResult::AlreadyGone => {}
            }
            crate::runtime::clear_transport_record_after_restart(Some(snapshot.pid)).map_err(
                |reason| {
                    format!(
                        "the transport record was not cleared: {reason}. It was left in place \
                         and nothing further was removed or started; run `omtc status` and \
                         decide from there"
                    )
                },
            )?;
            Ok(Some(snapshot))
        }
    }
}

/// What the tracked-transport step says when it found nothing to end
/// (issue #16, r20 review, finding 4). It is scoped to the RECORD: the
/// worker-record report at the end of the same command may still find a
/// live transport, and the two lines must not contradict.
const NO_TRACKED_TRANSPORT_TO_END: &str =
    "No transport record named a process this stop could end";

pub(crate) fn cmd_daemon_kill(kill_all: bool) {
    let holder_endpoint = if kill_all {
        Some(HolderEndpoint::capture())
    } else {
        None
    };
    let holder_to_stop = if kill_all {
        match holder_look() {
            SnapshotLook::Running(snapshot) => match RestartTarget::pinned(&snapshot, Role::Holder) {
                Ok(target) => Some(target),
                Err(reason) => {
                    eprintln!("{reason}");
                    std::process::exit(1);
                }
            },
            SnapshotLook::Absent => None,
            SnapshotLook::Unknown(why) => {
                eprintln!("pty-holder state unknown: {why}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    // What may be ENDED is judged with the exact command line, not with the
    // liberal reading that keeps a record (issue #16, codex round 13,
    // finding 2), and the process the first look snapshotted is the one
    // pinned and ended (r14 review, finding 2): a stale record, a recycled
    // number or a process that only starts like a transport must not be
    // signalled. A refusal keeps the record and stops this command —
    // including the holder half of `stop`.
    // 旧版 macOS 启动器可能只留下 worker.pid。先记下原进程，避免停止后来接手的实例。
    #[cfg(target_os = "macos")]
    let first_worker = crate::runtime::slot_worker_observation();
    #[cfg(target_os = "macos")]
    if let SnapshotLook::Unknown(why) = first_worker.look() {
        eprintln!("无法确认旧版启动器的进程，已取消停止 ({why})");
        std::process::exit(1);
    }
    let tracked = match look_and_end_tracked_transport(crate::runtime::end_transport_pinned)
    {
        Ok(found) => found,
        Err(reason) => {
            eprintln!("{reason}. The holder was left running too.");
            std::process::exit(1);
        }
    };
    #[cfg(target_os = "macos")]
    if let Err(reason) = sweep_stale_slot_worker(first_worker.snapshot(), tracked) {
        eprintln!("{reason}");
        std::process::exit(1);
    }
    let tracked_daemon_pid = tracked.map(|snapshot| snapshot.pid);
    if tracked_daemon_pid.is_none() {
        // Only the TRANSPORT RECORD is spoken about here (issue #16, r20
        // review, finding 4). The final report may still find a live
        // transport through `worker.pid`; saying "Transport not running"
        // now and "a transport … is still running" at the end would be two
        // contradictory lines, and a script reading stdout would see the
        // wrong one.
        println!("{NO_TRACKED_TRANSPORT_TO_END}");
        // Issue #12: with the pid file lost (takeover race), a live
        // transport escapes the tracked kill above — sweep scoped untracked
        // transports so `stop` truly stops. `stop` is destructive by
        // design: no ordering is guaranteed against a takeover registering
        // concurrently (the pid read below only excludes a transport that
        // owned the file when we looked).
        let pid_before = read_pid_file(&pid_file_path());
        if pid_before.is_some() {
            remove_pid_file_forced();
        }
        kill_orphan_daemons(pid_before);
    }

    if kill_all {
        if let Some(target) = holder_to_stop {
            if target.end("holder") == EndResult::StillThere {
                eprintln!("the pty-holder's exit could not be confirmed; its record was kept");
                std::process::exit(1);
            }
            if let Err(reason) = settle_the_holder_record(target.pid()) {
                eprintln!("the holder record could not be cleared: {reason}");
                std::process::exit(1);
            }
            if let Some(ref endpoint) = holder_endpoint
                && let Ok(seat) = crate::holder_seat::SeatLock::try_take()
                && let Err(reason) = endpoint.remove_if_unchanged(&seat)
            {
                eprintln!("could not remove stopped holder endpoint: {reason}");
                std::process::exit(1);
            }
        } else {
            println!("No tracked PTY holder was stopped");
        }
        kill_orphan_holders();
        // Clean up any stale holder endpoint left behind after an earlier crash
        // or reboot (when `holder_look()` returned `Absent` so the branch above
        // did not run) or after sweeping orphan holders on Windows.
        if let Ok(seat) = crate::holder_seat::SeatLock::try_take() {
            #[cfg(windows)]
            {
                let port_path = holder::holder_socket_path().with_extension("port");
                if port_path.exists()
                    && crate::runtime::probe_port_file(&port_path)
                        == crate::runtime::HolderProbe::ListenerGone
                {
                    let endpoint = HolderEndpoint::capture();
                    if let Err(reason) = endpoint.remove_if_unchanged(&seat) {
                        eprintln!("could not remove stale holder port file: {reason}");
                        std::process::exit(1);
                    }
                }
            }
            #[cfg(unix)]
            {
                let _ = seat;
            }
        }
        kill_orphan_daemons(tracked_daemon_pid);
    }
    // `stop` reports rather than succeeds when a transport is still running
    // (issue #16, r17 review, finding 4). The orphan-transport sweep leaves
    // the process `worker.pid` names alone — it is the launcher worker's to
    // judge, and `stop` has no worker stage. With the transport record lost
    // and a stable `worker.pid` naming the live transport, the old command
    // printed success over a running transport. Conservatively keep the
    // process and return unfinished; ending it needs its own authorization.
    if let Err(reason) = report_a_transport_left_running() {
        eprintln!("{reason}");
        std::process::exit(1);
    }
}

/// The `worker.pid`-named transport of this installation that `stop` left
/// running, worded as unfinished business (issue #16, r17 review, finding
/// 4). `Ok(())` only when no such transport is there, or none can be shown
/// to be one.
pub(crate) fn report_a_transport_left_running() -> Result<(), String> {
    match crate::runtime::worker_recorded_transport() {
        Ok(None) => Ok(()),
        Ok(Some(snapshot)) => Err(format!(
            "a transport (pid {}) is still running: the launcher's worker record names it, so \
             this stop left it in place (ending the launcher's worker is not part of `omtc \
             stop`). Run `omtc status` and decide from there",
            snapshot.pid
        )),
        Err(why) => Err(format!(
            "whether a transport is still running cannot be told ({why}); this stop left the \
             process worker.pid names alone. Run `omtc status` once that can be read"
        )),
    }
}

/// What the holder's endpoint looked like when an explicit restart decided
/// to end the holder (issue #16, codex rounds 12 and 13, finding 5). After
/// the death, the endpoint is removed only while it is still this identity.
///
/// Removal CLAIMS the name first — rename to a private name, re-read/stat
/// the claimed file, delete only when it is still the captured one, put it
/// back otherwise — so a successor that lands between the check and the
/// unlink is never deleted: the unlink acts on the private name, and what
/// arrived at the record's path is left as it is. The caller holds the
/// holder's seat (`SeatLock`) across this, the same exclusivity the
/// publisher takes before it binds: no holder of this build can publish an
/// endpoint while it is held.
#[cfg(unix)]
struct HolderEndpoint {
    path: std::path::PathBuf,
    identity: Option<(u64, u64)>,
}

#[cfg(unix)]
impl HolderEndpoint {
    fn capture() -> Self {
        use std::os::unix::fs::MetadataExt;
        let path = holder::holder_socket_path();
        let identity = std::fs::metadata(&path)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()));
        Self { path, identity }
    }

    fn remove_if_unchanged(&self, seat: &crate::holder_seat::SeatLock) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        let _ = seat;
        // Nothing was there when the endpoint was captured (issue #16, r14
        // review, finding 4): that is "still absent", NOT a licence to go
        // on. An endpoint that appeared since may be a successor that just
        // published — it is left alone and the restart stops.
        let Some(before) = self.identity else {
            return match std::fs::metadata(&self.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Ok(_) => Err(format!(
                    "a pty-holder endpoint appeared at {} after the restart captured an absent \
                     one; it may be a successor, so nothing further was removed or started",
                    self.path.display()
                )),
                Err(error) => Err(format!(
                    "the pty-holder endpoint {} cannot be looked at ({error}); nothing further \
                     was removed or started",
                    self.path.display()
                )),
            };
        };
        let Some(claim) = claim_path(&self.path) else {
            return Err(format!(
                "the holder endpoint {} has no file name to claim; nothing further was removed \
                 or started",
                self.path.display()
            ));
        };
        match std::fs::rename(&self.path, &claim) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "the holder endpoint {} could not be claimed for removal ({error}); nothing \
                     further was removed or started",
                    self.path.display()
                ))
            }
            Ok(()) => {}
        }
        let claimed = std::fs::metadata(&claim)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()));
        if claimed == Some(before) {
            return std::fs::remove_file(&claim).map_err(|error| {
                format!(
                    "the holder endpoint was claimed at {} but could not be removed ({error}); \
                     nothing further was removed or started",
                    claim.display()
                )
            });
        }
        // A successor's file was at the path when it was claimed: put it
        // back without replacing anything that is there now.
        let put_back = crate::runtime::put_back_without_replacing(&claim, &self.path);
        Err(format!(
            "the holder endpoint {} changed hands while it was being removed ({put_back:?}); \
             what is there now was left alone, and nothing further was removed or started",
            self.path.display()
        ))
    }
}

/// The private name an endpoint is claimed under while it is removed.
fn claim_path(path: &Path) -> Option<std::path::PathBuf> {
    let mut claimed = path.file_name()?.to_os_string();
    claimed.push(format!(".removed-by-{}", std::process::id()));
    Some(path.with_file_name(claimed))
}

#[cfg(windows)]
struct HolderEndpoint {
    path: std::path::PathBuf,
    content: Option<Vec<u8>>,
}

#[cfg(windows)]
impl HolderEndpoint {
    fn capture() -> Self {
        let path = holder::holder_socket_path().with_extension("port");
        let content = std::fs::read(&path).ok();
        Self { path, content }
    }

    fn remove_if_unchanged(&self, seat: &crate::holder_seat::SeatLock) -> Result<(), String> {
        let _ = seat;
        // Captured absent, but one is there now: a successor may have
        // published. Leave it and stop (issue #16, r14 review, finding 4).
        let Some(before) = &self.content else {
            return match std::fs::read(&self.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Ok(_) => Err(format!(
                    "a pty-holder endpoint appeared at {} after the restart captured an absent \
                     one; it may be a successor, so nothing further was removed or started",
                    self.path.display()
                )),
                Err(error) => Err(format!(
                    "the pty-holder endpoint {} cannot be looked at ({error}); nothing further \
                     was removed or started",
                    self.path.display()
                )),
            };
        };
        let Some(claim) = claim_path(&self.path) else {
            return Err(format!(
                "the holder endpoint {} has no file name to claim; nothing further was removed \
                 or started",
                self.path.display()
            ));
        };
        match std::fs::rename(&self.path, &claim) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "the holder endpoint {} could not be claimed for removal ({error}); nothing \
                     further was removed or started",
                    self.path.display()
                ))
            }
            Ok(()) => {}
        }
        match std::fs::read(&claim) {
            Ok(now) if &now == before => std::fs::remove_file(&claim).map_err(|error| {
                format!(
                    "the holder endpoint was claimed at {} but could not be removed ({error}); \
                     nothing further was removed or started",
                    claim.display()
                )
            }),
            Ok(_) => {
                let put_back = crate::runtime::put_back_without_replacing(&claim, &self.path);
                Err(format!(
                    "the holder endpoint {} changed hands while it was being removed \
                     ({put_back:?}); what is there now was left alone, and nothing further was \
                     removed or started",
                    self.path.display()
                ))
            }
            Err(error) => {
                let put_back = crate::runtime::put_back_without_replacing(&claim, &self.path);
                Err(format!(
                    "the claimed holder endpoint {} could not be read ({error}, {put_back:?}); \
                     nothing further was removed or started",
                    claim.display()
                ))
            }
        }
    }
}

/// Take the holder's seat for the cleanup tail of an explicit restart
/// (issue #16, codex round 13, finding 5). It is the same exclusive
/// mechanism a holder takes before it publishes its record and endpoint:
/// while it is held no holder of this build can start, so the records and
/// endpoint just verified stay the ones being removed. A seat that is HELD
/// is a holder (or a start) that got there first; one that cannot be asked
/// about establishes nothing. Both stop the restart before the orphan
/// sweep and the spawn.
fn take_holder_seat_for_restart() -> crate::holder_seat::SeatLock {
    use crate::holder_seat::{SeatError, SeatLock};
    match SeatLock::prepare()
        .map_err(SeatError::Unavailable)
        .and_then(|()| SeatLock::try_take())
    {
        Ok(seat) => seat,
        Err(SeatError::Held) => {
            write_stderr_line(
                "a pty-holder holds the seat — it is running, or another start is about to \
                 spawn one. Nothing further was removed or started; run `omtc status` and \
                 decide from there.",
            );
            std::process::exit(1);
        }
        Err(SeatError::Unavailable(why)) => {
            write_stderr_line(format_args!(
                "the pty-holder's seat cannot be asked about ({why}), so no holder can be \
                 kept apart from this restart's cleanup. Nothing further was removed or \
                 started."
            ));
            std::process::exit(1);
        }
    }
}

/// The restart's transport phase (issue #16, r15 review, finding 1): look at
/// the record and end the transport when one is there; when the look said
/// `Absent`, RE-JUDGE the record before the caller's first side effect
/// (removing the version stamp, sweeping orphans). The r15 rewrite returned
/// from an absent look without the parent's absence check, so a transport
/// that registered in that window — or a record that could not be read —
/// was reported "not running" and the orphan sweep could end its process.
///
/// The two operations are injected so the ordering is exercised by the
/// caller's own phase (the regression drives the production
/// `clear_transport_record_after_restart(None)`).
pub(crate) fn restart_transport_step(
    look_and_end: impl FnOnce() -> Result<Option<crate::runtime::ProcessSnapshot>, String>,
    absent_recheck: impl FnOnce() -> Result<(), String>,
) -> Result<Option<crate::runtime::ProcessSnapshot>, String> {
    let tracked = look_and_end()?;
    if tracked.is_none() {
        absent_recheck()?;
    }
    Ok(tracked)
}

#[cfg(target_os = "macos")]
fn restore_paused_launch_agent(guard: &mut Option<crate::autostart::PausedLaunchAgent>) {
    if let Some(g) = guard.as_mut() {
        g.restore();
    }
}

#[cfg(not(target_os = "macos"))]
fn restore_paused_launch_agent(_guard: &mut Option<()>) {}

pub(crate) fn cmd_daemon_restart() {
    // Full restart with death-confirmation and post-spawn readiness check.
    // The old version was a silent no-op whenever the dying transport left
    // its PID file behind (remove_pid_file is ownership-guarded) — the new
    // daemon saw "AlreadyRunning" and exited, leaving the device half-broken
    // until a manual kill -9 + takeover (pve incident).
    //
    // This recycles the pty-holder too — live sessions are LOST. The
    // session-preserving variant is `omtc takeover` (holder untouched).
    const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    // An explicit restart still must not act on a record it cannot judge
    // (issue #16, codex rounds 10 and 11, findings 5): the pid may be the
    // transport (or the holder) or an innocent process with an unreadable
    // command line. Both roles are judged BEFORE anything is ended — a
    // holder record that cannot be told apart from a live holder must not
    // fall into the "remove its pid file and socket" path after the
    // transport is already gone.
    if let TransportHeal::Unverifiable { pid, why } = assess_transport_state() {
        let named = pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
        eprintln!(
            "transport state unknown{named}: {why}. Nothing was ended, removed or started; \
             `omtc restart` needs to know what it would end."
        );
        std::process::exit(1);
    }
    // The holder this restart MEANS to end is the one the first look saw
    // (issue #16, r14 review, finding 4): the transport and the launcher's
    // worker are ended in between, and a holder that replaced it — or that
    // appeared where there was none — must not be signalled as if it were
    // the original. Its snapshot is kept; the second look is compared with
    // it below.
    let first_holder = match crate::runtime::holder_look() {
        crate::runtime::SnapshotLook::Running(snapshot) => Some(snapshot),
        crate::runtime::SnapshotLook::Absent => None,
        crate::runtime::SnapshotLook::Unknown(why) => {
            eprintln!(
                "pty-holder state unknown: {why}. Nothing was ended, removed or started; \
                 `omtc restart` needs to know what it would end."
            );
            std::process::exit(1);
        }
    };
    let pinned_holder = first_holder.map(|snapshot| {
        RestartTarget::pinned(&snapshot, Role::Holder).unwrap_or_else(|reason| {
            eprintln!("{reason}");
            std::process::exit(1);
        })
    });
    // The worker the restart MEANS to sweep is the one the first look saw,
    // recorded BEFORE the transport is ended (issue #16, r15 review,
    // finding 3): a worker that registers while the transport is being
    // ended belongs to another start, and a worker that reuses the ended
    // transport's number is not the process that end dealt with (the sweep
    // compares instances). An unjudgeable record stops the restart here,
    // before the transport and the holder.
    // The observation keeps the registration the look judged (pid AND
    // instance, even for an `Absent` verdict): the transport sweep must be
    // able to tell the same pre-existing record from one that registered
    // while the restart waited (issue #16, r18 review, finding 1).
    let first_worker = crate::runtime::slot_worker_observation();
    if let crate::runtime::SnapshotLook::Unknown(why) = first_worker.look() {
        eprintln!(
            "the launcher's worker (worker.pid) cannot be judged: {why}. Nothing was \
             ended, removed or started; `omtc restart` needs to know what it would end."
        );
        std::process::exit(1);
    }
    // The endpoint and the orphan holders this restart may touch are the
    // ones visible NOW, before the transport/worker waits (issue #16, r15
    // review, finding 5): removing an endpoint only while it is still that
    // file, and ending an orphan holder only after re-verifying the SAME
    // instance, both need an observation older than the wait. A later
    // enumeration would mint candidates the restart never saw (an old-build
    // holder that just started, or a new holder waiting for the seat).
    let first_endpoint = HolderEndpoint::capture();
    let first_orphan_holders = crate::runtime::orphan_holder_snapshots();
    // The transports this restart may sweep are the ones visible NOW, for
    // the same reason as the holders (issue #16, r16 review, finding 1): a
    // later enumeration minted candidates the restart never saw, including a
    // transport or launcher worker that registered while the transport was
    // being ended.
    let first_orphan_transports = crate::runtime::orphan_transport_snapshots();
    // Protect ourselves from SIGHUP / SIGPIPE / holder PGID teardown before
    // ending the transport and pty-holder (e.g. when `omtc restart -y` is run
    // from inside an OMT terminal session).
    detach_from_holder_lifecycle();
    #[cfg(target_os = "macos")]
    let mut paused_launch_agent = original_exe_path()
        .ok()
        .and_then(|exe| crate::autostart::pause_user_launch_agent_for_restart(&exe));
    #[cfg(not(target_os = "macos"))]
    let mut paused_launch_agent: Option<()> = None;
    // The registration the FIRST look observed, so the sweep can tell "the
    // record the restart set out to sweep, unchanged" from "a worker that
    // registered meanwhile". It is bound to that look (pid AND instance,
    // even when the verdict was `Absent`), not to a record re-read now: a
    // `worker.pid` written after the look (including one for a worker the
    // look found absent, or one reusing its number with another instance)
    // is a new registration and must stop the restart (issue #16, r17
    // review, finding 1; r18 review, finding 1).
    // 1. Stop the transport and CONFIRM it died. The look is repeated here
    // so the record still has to be judgeable at the moment of acting: a
    // record that turned unreadable since the assessment is not "nothing
    // running". The snapshot that look read is the process that is pinned
    // and ended — with the signal, the TERM→KILL escalation and the wait
    // all through the same pin (issue #16, r14 review, finding 2). A
    // refusal or an unconfirmed exit keeps the record and stops the restart
    // before the holder and before anything is started again.
    let tracked_snapshot = match restart_transport_step(
        || look_and_end_tracked_transport(crate::runtime::end_transport_pinned),
        || crate::runtime::clear_transport_record_after_restart(None),
    ) {
        Ok(found) => found,
        Err(reason) => {
            eprintln!("{reason}. Nothing further was ended, removed or started.");
            restore_paused_launch_agent(&mut paused_launch_agent);
            std::process::exit(1);
        }
    };
    let tracked = tracked_snapshot.map(|snapshot| snapshot.pid);
    if tracked.is_none() {
        println!("Transport not running");
    }
    remove_runtime_version_file();

    // 2. Sweep takeover supervisors / stray transports not tracked by the
    //    PID file (they would otherwise race the fresh daemon). Only the
    //    instances confirmed BEFORE the waits are ended, and a transport or
    //    worker that registered meanwhile stops the restart before the
    //    holder and the spawn (issue #16, r16 review, finding 1).
    if let Err(reason) =
        crate::runtime::kill_confirmed_orphan_transports(&first_orphan_transports, &first_worker)
    {
        eprintln!("{reason}. Nothing further was removed or started.");
        restore_paused_launch_agent(&mut paused_launch_agent);
        std::process::exit(1);
    }

    // 2b. Sweep the previous slot worker (worker.pid). The slot bootstrap
    //     refuses to start a new worker while that pid lives
    //     ("worker already running; exiting"), and its failures are
    //     invisible to this flow — without the sweep a live-but-untracked
    //     slot worker turned every restart into a 15s ready timeout (win
    //     incident 2026-09-14). The record is judged by the slot worker's
    //     own evidence and ended through a pin; a worker that cannot be
    //     judged keeps its record and stops the restart here (issue #16,
    //     r14 review, finding 2).
    if let Err(reason) = sweep_stale_slot_worker(first_worker.snapshot(), tracked_snapshot) {
        eprintln!("{reason}. Nothing further was removed or started.");
        restore_paused_launch_agent(&mut paused_launch_agent);
        std::process::exit(1);
    }

    // 3. Recycle the holder as well (PTY sessions are lost). The second
    // look is compared with the FIRST (`holder_after_wait`): a holder that
    // appeared while the restart waited, or one that replaced the first,
    // stops the restart BEFORE any signal — it is not the holder this
    // restart set out to end (issue #16, r14 review, finding 4).
    //
    // The seat is held from the end of the holder until the orphan sweep
    // and the spawn are about to run (issue #16, codex round 13, finding
    // 5): a successor of this build that takes it stops the restart
    // instead of losing its endpoint. The seat is dropped right before the
    // fresh daemon is spawned. A holder of a PREVIOUS build holds no seat;
    // the endpoint probes below (and the identity captured before the
    // observations) are what stand between it and a destructive cleanup.
    let seat = match crate::runtime::holder_after_wait(first_holder, crate::runtime::holder_look())
    {
        crate::runtime::HolderAfterWait::Same(snapshot) => {
            let pid = snapshot.pid;
            // `first_endpoint` is what the endpoint looked like BEFORE the
            // waits: removal after the death only happens while it is still
            // that very file (issue #16, codex round 12, finding 5; r15
            // review, finding 5 moved the capture here from after the
            // waits).
            let target = pinned_holder.expect("a matching holder had a pin before the waits");
            if target.end("holder") == EndResult::StillThere {
                write_stderr_line(format_args!(
                    "the exit of holder (pid {pid}) could not be confirmed; \
                     its records were kept and restart stopped"
                ));
                restore_paused_launch_agent(&mut paused_launch_agent);
                std::process::exit(1);
            }
            if let Err(reason) = settle_the_holder_record(pid) {
                write_stderr_line(format_args!(
                    "the holder record was not cleared: {reason}. Nothing further was \
                     removed or started; run `omtc status` and decide from there."
                ));
                restore_paused_launch_agent(&mut paused_launch_agent);
                std::process::exit(1);
            }
            // After the wait, a holder may have registered, or an old-build
            // one (which takes no seat) may already answer. Either is a
            // successor; only "nobody is there and nobody answers" lets the
            // endpoint removal run.
            match crate::runtime::holder_look() {
                crate::runtime::SnapshotLook::Absent => {}
                crate::runtime::SnapshotLook::Running(snapshot) => {
                    write_stderr_line(format_args!(
                        "a pty-holder (pid {}) registered while the old holder was being \
                         ended; it is not the holder this restart looked at, so nothing \
                         further was removed or started",
                        snapshot.pid
                    ));
                    std::process::exit(1);
                }
                crate::runtime::SnapshotLook::Unknown(why) => {
                    write_stderr_line(format_args!(
                        "whether a pty-holder took over cannot be told ({why}); nothing \
                         further was removed or started"
                    ));
                    std::process::exit(1);
                }
            }
            match crate::runtime::probe_holder_endpoint() {
                crate::runtime::HolderProbe::ListenerGone => {}
                crate::runtime::HolderProbe::Ready => {
                    write_stderr_line(
                        "a pty-holder answered its endpoint after the old holder ended — a \
                         successor is there; nothing further was removed or started",
                    );
                    std::process::exit(1);
                }
                crate::runtime::HolderProbe::NoAnswer => {
                    write_stderr_line(
                        "the pty-holder endpoint did not answer after the old holder ended; a \
                         holder may still own sessions behind it, so nothing further was \
                         removed or started",
                    );
                    std::process::exit(1);
                }
            }
            let seat = take_holder_seat_for_restart();
            if let Err(reason) = first_endpoint.remove_if_unchanged(&seat) {
                write_stderr_line(reason);
                restore_paused_launch_agent(&mut paused_launch_agent);
                std::process::exit(1);
            }
            seat
        }
        crate::runtime::HolderAfterWait::Absent => {
            write_stdout_line("PTY holder not running");
            // Only records and an endpoint that certainly belong to no
            // holder go; one that started answering, or registered, while
            // the restart looked keeps everything (issue #16, codex rounds
            // 12 and 13, finding 5). The endpoint identity was captured
            // BEFORE the waits and probes (r14 review, finding 4; r15
            // review, finding 5): a successor's endpoint that appears
            // afterwards is not mistaken for the original.
            let seat = take_holder_seat_for_restart();
            if let Err(reason) = clear_stale_holder_records_after_restart(&seat) {
                write_stderr_line(format_args!(
                    "the pty-holder records were not cleared: {reason}. Nothing further was \
                     removed or started; run `omtc status` and decide from there."
                ));
                restore_paused_launch_agent(&mut paused_launch_agent);
                std::process::exit(1);
            }
            if let Err(reason) = first_endpoint.remove_if_unchanged(&seat) {
                write_stderr_line(reason);
                restore_paused_launch_agent(&mut paused_launch_agent);
                std::process::exit(1);
            }
            seat
        }
        crate::runtime::HolderAfterWait::Appeared(pid) => {
            write_stderr_line(format_args!(
                "a pty-holder (pid {pid}) appeared while the restart waited; it is not the \
                 holder the restart set out to end, so nothing further was ended, removed or \
                 started"
            ));
            restore_paused_launch_agent(&mut paused_launch_agent);
            std::process::exit(1);
        }
        crate::runtime::HolderAfterWait::Replaced(pid) => {
            write_stderr_line(format_args!(
                "the pty-holder the restart looked at is gone and pid {pid} is another holder \
                 now; nothing further was ended, removed or started"
            ));
            restore_paused_launch_agent(&mut paused_launch_agent);
            std::process::exit(1);
        }
        crate::runtime::HolderAfterWait::Unknown(why) => {
            write_stderr_line(format_args!(
                "pty-holder state unknown: {why}. Nothing further was ended or removed; \
                 `omtc restart` needs to know what it would end."
            ));
            restore_paused_launch_agent(&mut paused_launch_agent);
            std::process::exit(1);
        }
    };
    // The tail ends only the first-round instances, and stops the restart
    // when a holder registered meanwhile or its ownership cannot be told
    // (issue #16, r16 review, finding 3): a record with a parseable pid
    // proves a REGISTRATION, not that the pid is live or is the owner — a
    // dead pid in it still stops the tail (r21 review, finding 4).
    if let Err(reason) = crate::runtime::kill_confirmed_orphan_holders(&first_orphan_holders) {
        write_stderr_line(format_args!("{reason}. Nothing further was removed or started."));
        restore_paused_launch_agent(&mut paused_launch_agent);
        std::process::exit(1);
    }
    drop(seat);

    // 4. Spawn the fresh daemon and VERIFY it actually came up. A bare
    //    spawn-and-print gave restart a false success even when the new
    //    daemon exited immediately.
    restore_paused_launch_agent(&mut paused_launch_agent);
    start_daemon_background();
    match wait_daemon_ready_or_report(READY_TIMEOUT) {
        Some(pid) => {
            write_stdout_line(format_args!(
                "Restart complete (transport pid {pid}, holder recycled)"
            ));
        }
        None => std::process::exit(1),
    }
}

/// Wait for the freshly spawned daemon and, on timeout, print an actionable
/// error — including the slot-bootstrap side of the handoff, which only
/// lands in autostart.log (a locked slot or a live stale worker makes the
/// bootstrap exit without starting anything; win incident 2026-09-14).
/// Returns the daemon pid, or None after reporting (callers exit).
pub(crate) fn wait_daemon_ready_or_report(timeout: std::time::Duration) -> Option<u32> {
    let current = crate::current_client_version();
    wait_daemon_ready_or_report_for_version(timeout, &current)
}

/// Like [`wait_daemon_ready_or_report`], waiting for a daemon stamped with
/// `expected_version` (used by `omtc upgrade`, where the running upgrader is
/// still the old binary in memory while the newly spawned daemon stamps the
/// new binary's version).
pub(crate) fn wait_daemon_ready_or_report_for_version(
    timeout: std::time::Duration,
    expected_version: &str,
) -> Option<u32> {
    match wait_daemon_ready_for_version(timeout, expected_version) {
        Some(pid) => Some(pid),
        None => {
            let transport_log = omt_common::paths::terminal_log_path();
            #[cfg(windows)]
            {
                let bootstrap_log = omt_common::paths::autostart_log_path();
                write_stderr_line(format_args!(
                    "daemon did not become ready within {timeout:?}. Next steps:\n\
                     \x20 1. check the transport log: {}\n\
                     \x20 2. check the slot bootstrap log: {} — a locked slot\n\
                     \x20    or a stale worker recorded in worker.pid makes the handoff\n\
                     \x20    fail silently\n\
                     \x20 3. run `omtc status`\n\
                     \x20 4. if a stale process remains, `kill -9 <pid>` it and run `omtc start`",
                    transport_log.display(),
                    bootstrap_log.display(),
                ));
                if let Some(tail) = crate::cli_util::tail_lines(&bootstrap_log, 8) {
                    write_stderr_line(format_args!("slot bootstrap log tail:\n{tail}"));
                }
            }
            #[cfg(not(windows))]
            {
                write_stderr_line(format_args!(
                    "daemon did not become ready within {timeout:?}. Next steps:\n\
                     \x20 1. check the transport log: {}\n\
                     \x20 2. run `omtc status`\n\
                     \x20 3. if a stale process remains, `kill -9 <pid>` it and run `omtc start`",
                    transport_log.display(),
                ));
                if let Some(tail) = crate::cli_util::tail_lines(&transport_log, 8) {
                    write_stderr_line(format_args!("transport log tail:\n{tail}"));
                }
            }
            None
        }
    }
}

/// The `omtc status` line about a holder that `is_holder_running` did not
/// recognize, from what its pid record says (issue #16, codex round 8).
/// Pure half of the `else` arm of [`cmd_daemon_list`]. Only a record that
/// names a process that is certainly gone is worded as "not running";
/// everything else says what could not be told. Nothing is removed either
/// way — the command reports.
fn holder_record_line(record: crate::runtime::HolderRecord, recorded: Option<&str>) -> String {
    use crate::runtime::HolderRecord;
    match record {
        HolderRecord::Holder(pid) => {
            // It came up between the two reads: say so.
            match holder_age_note(recorded) {
                Some(note) => format!("PTY holder running (pid {pid}); {note}"),
                None => format!("PTY holder running (pid {pid})"),
            }
        }
        HolderRecord::Gone(None) => "PTY holder not running".to_string(),
        HolderRecord::Gone(Some(was)) => {
            format!("PTY holder not running (stale pid file, was {was})")
        }
        HolderRecord::Unreadable(reason) => format!(
            "PTY holder: its record {reason}, so whether one is running cannot be told. The \
             record was NOT removed — a pty-holder that lost its record may still be running \
             with live sessions. `omtc restart` rebuilds the holder (live sessions are lost)."
        ),
        HolderRecord::Other(pid, reason) => format!(
            "PTY holder: its record names pid {pid}, which {reason}, so whether it is the \
             holder cannot be told. Nothing was changed — if it is a pty-holder, it may still \
             be running with live sessions. Run `omtc status` again later, or `omtc restart` \
             to rebuild the holder (live sessions are lost)."
        ),
    }
}

/// What `omtc status` adds about a RUNNING holder (issue #16, old-holder
/// compatibility): `None` when it is current, else what the user should
/// know — that it is older, and how to change that. A holder KNOWN to be
/// below the compatibility floor cannot be connected to on Windows; one
/// whose version is not readable merely has to prove its identity there
/// (issue #16, codex round 6: the two get different words). Pure half of
/// the status line in [`cmd_daemon_list`].
fn holder_age_note(recorded: Option<&str>) -> Option<String> {
    use omt_common::version::HolderVersionClass::{Current, Legacy, Proves, TooOld, Unknown};
    // Nothing recorded reads as nothing recorded, whatever whitespace says.
    let recorded = recorded.map(str::trim).filter(|recorded| !recorded.is_empty());
    let shown = recorded.unwrap_or("<unknown>");
    let current = omt_common::version::HOLDER;
    let floor = omt_common::version::HOLDER_COMPATIBLE_SINCE;
    match recorded.map_or(Unknown, omt_common::version::holder_version_class) {
        Current => None,
        Legacy => Some(format!(
            "HOLDER {shown}, older than this omtc's {current} — the sessions in it are kept, \
             and it predates holder-side IPC authentication; what this omtc changed on the \
             holder side (security fixes included) takes effect only after `omtc restart`, \
             which interrupts the sessions open then"
        )),
        Proves => Some(format!(
            "HOLDER {shown}, older than this omtc's {current} — the sessions in it are kept; \
             what this omtc changed on the holder side (security fixes included) takes \
             effect only after `omtc restart`, which interrupts the sessions open then"
        )),
        TooOld => Some(format!(
            // Only Windows cannot connect to a holder below the floor: on
            // Unix a holder of any age is reached without a handshake.
            //
            // Kept together with its transport by an upgrade (issue #16,
            // codex round 7): the sessions are the user's, and the
            // holder-side fixes are not in until it is restarted.
            "HOLDER {shown}, older than this omtc's {current} — the sessions in it are kept, \
             and what this omtc changed on the holder side (security fixes included) takes \
             effect only after `omtc restart`, which interrupts the sessions open then. This \
             omtc supports holders back to {floor}: on Windows its commands cannot connect \
             to this one until it is restarted"
        )),
        Unknown => Some(format!(
            // Kept together with its transport by an upgrade, like one known
            // to be too old (issue #16, codex round 7). No AGE is inferred:
            // whether this holder can prove its identity is exactly what is
            // not known (issue #16, codex round 7, P2 — "cannot prove" was
            // worded as "older than the floor").
            "HOLDER {shown}: no version this omtc can read (this omtc's is {current}) — the \
             sessions in it are kept, and what this omtc changed on the holder side (security \
             fixes included) takes effect only after `omtc restart`, which interrupts the \
             sessions open then. Its commands on Windows ask the holder to prove its identity; \
             a holder that cannot prove it cannot be connected to there until it is restarted"
        )),
    }
}

#[cfg(test)]
mod daemon_launch_tests {
    #[test]
    fn background_start_no_longer_routes_through_the_launcher() {
        let src = include_str!("daemon_ctl.rs");
        // Scan the implementation region only: the assertion's own literal
        // must not match itself.
        let impl_part = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            !impl_part.contains("omtc_launcher_path"),
            "daemon start must spawn omtc directly, not the launcher"
        );
    }

    /// issue #16, r14 review (finding 2): `omtc stop` and the explicit
    /// `omtc restart` share one transport step: look once, re-verify and
    /// pin that snapshot, end it through the pin, settle the record only
    /// after a confirmed exit. The old path kept a bare number, re-looked
    /// later and signalled by number (TERM, then KILL on the same number).
    #[test]
    fn stop_and_restart_end_the_snapshotted_transport_through_the_pin() {
        let src = include_str!("daemon_ctl.rs");
        let helper = src
            .split("fn look_and_end_tracked_transport(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("look_and_end_tracked_transport is in this file");
        assert!(
            helper.contains("crate::runtime::daemon_termination_look()"),
            "the record is judged with the termination reading: {helper}"
        );
        assert!(
            helper.contains("crate::runtime::end_transport_if_authorized(&snapshot, terminate)"),
            "the snapshotted process is re-verified and passed to the pin: {helper}"
        );
        assert!(
            helper.contains("EndResult::StillThere"),
            "an unconfirmed exit stops the caller before its record is settled: {helper}"
        );
        assert!(
            helper.contains("clear_transport_record_after_restart(Some(snapshot.pid))"),
            "the record is settled only while it still names the ended process: {helper}"
        );
        let body = |name: &str| {
            src.split(name)
                .nth(1)
                .and_then(|rest| rest.split("\n}\n").next())
                .expect("the command is in this file")
        };
        for command in ["pub(crate) fn cmd_daemon_kill(", "pub(crate) fn cmd_daemon_restart("] {
            let command = body(command);
            assert!(
                command.contains(
                    "look_and_end_tracked_transport(crate::runtime::end_transport_pinned)"
                ),
                "the transport is ended only through the pinned, snapshotted step: {command}"
            );
            assert!(
                !command.contains("kill_process(pid, \"transport\")"),
                "no termination by bare number remains: {command}"
            );
        }
        let stop = body("pub(crate) fn cmd_daemon_kill(");
        assert!(
            !stop.contains("remove_pid_file_forced();\n    } else {\n        println!(\"Transport not running\")"),
            "the tracked branch does not unlink the record after an unconfirmed end: {stop}"
        );
        assert!(
            stop.find("look_and_end_tracked_transport(").unwrap()
                < stop.find("target.end(\"holder\")").unwrap(),
            "a refused transport leaves the holder running too: {stop}"
        );
    }

    #[test]
    fn the_worker_binding_is_the_first_look_and_stop_reports_what_it_left() {
        let src = include_str!("daemon_ctl.rs");
        let body = |name: &str| {
            src.split(name)
                .nth(1)
                .and_then(|rest| rest.split("\n}\n").next())
                .expect("the function is in this file")
        };
        let restart = body("pub(crate) fn cmd_daemon_restart(");
        assert!(
            restart.contains("let first_worker = crate::runtime::slot_worker_observation();"),
            "the worker registration is bound to the first look's observation: {restart}"
        );
        assert!(
            !restart.contains("let first_worker_record = read_pid_file("),
            "the sweep no longer accepts a record re-read after the first look: {restart}"
        );
        assert!(
            restart.contains("kill_confirmed_orphan_transports(&first_orphan_transports, &first_worker)"),
            "the bound observation is what the sweep consumes: {restart}"
        );
        let stop = body("pub(crate) fn cmd_daemon_kill(");
        assert!(
            stop.contains("report_a_transport_left_running()"),
            "stop reports a transport left running: {stop}"
        );
        assert!(
            stop.contains("std::process::exit(1)"),
            "and returns unfinished: {stop}"
        );
        let report = body("fn report_a_transport_left_running(");
        assert!(
            report.contains("crate::runtime::worker_recorded_transport()"),
            "the report asks the worker record what it names: {report}"
        );
    }

    #[test]
    fn the_tracked_step_does_not_claim_the_whole_command_state() {
        let src = include_str!("daemon_ctl.rs");
        let stop = src
            .split("pub(crate) fn cmd_daemon_kill(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("the stop command is in this file");
        assert!(
            stop.contains("println!(\"{NO_TRACKED_TRANSPORT_TO_END}\")"),
            "the tracked step prints the record-scoped line: {stop}"
        );
        assert!(
            !stop.contains("println!(\"Transport not running\")"),
            "the whole-command claim is gone from stop: {stop}"
        );
        // The two lines are compatible: the first names what the RECORD
        // said, not whether anything is running at the end of the command.
        assert!(super::NO_TRACKED_TRANSPORT_TO_END.contains("record"));
        assert!(!super::NO_TRACKED_TRANSPORT_TO_END.contains("Transport not running"));
        assert!(
            stop.find("report_a_transport_left_running()").unwrap()
                > stop.find("NO_TRACKED_TRANSPORT_TO_END").unwrap(),
            "the overall verdict comes after the record-scoped line: {stop}"
        );
    }

    /// Regression lock for the restart reliability fix: the sequence must
    /// confirm process death through the transport step, settle the record
    /// BEFORE spawning, and verify readiness after (the pve "restart is a
    /// silent no-op" incident).
    #[test]
    fn restart_implementation_follows_the_reliable_sequence() {
        let src = include_str!("daemon_ctl.rs");
        let body_start = src.find("pub(crate) fn cmd_daemon_restart").unwrap();
        let body_end = src[body_start..]
            .find("\n}\n")
            .map(|i| body_start + i)
            .unwrap_or(src.len());
        let body = &src[body_start..body_end];
        // issue #16, codex round 12 (finding 5): the record is SETTLED
        // against the process this restart ended, never unlinked by path —
        // a successor's record written during the wait must survive.
        assert!(
            !body.contains("remove_pid_file_forced"),
            "the transport record is claimed and verified, not removed by path"
        );
        assert!(
            body.contains("remove_runtime_version_file"),
            "must clear the version stamp"
        );
        assert!(
            body.contains("look_and_end_tracked_transport(crate::runtime::end_transport_pinned)"),
            "the transport is ended through the pinned snapshot"
        );
        assert!(
            body.find("look_and_end_tracked_transport")
                .unwrap()
                < body.find("start_daemon_background").unwrap(),
            "the transport step finishes BEFORE spawning the new daemon"
        );
        // issue #16, r15 review (finding 1): an absent transport look is
        // re-judged before the first side effect.
        assert!(
            body.contains("restart_transport_step(")
                && body.contains("clear_transport_record_after_restart(None)")
                && body.find("restart_transport_step(").unwrap()
                    < body.find("remove_runtime_version_file").unwrap(),
            "the absent-record re-check runs before the version stamp and the orphan sweep: {body}"
        );
        assert!(
            body.contains("wait_daemon_ready"),
            "must verify the new daemon became ready"
        );
        // issue #16, codex round 11 (finding 5) and r14 review (finding 2):
        // a record that cannot be judged is not ended, removed or
        // overwritten; the transport step reports it and the command exits.
        assert!(
            body.contains("crate::runtime::holder_look()")
                && body.matches("SnapshotLook::Unknown(why)").count() >= 1,
            "a holder record that cannot be judged stops the restart"
        );
        assert!(
            body.contains("crate::runtime::holder_look()"),
            "the holder is judged before its pid file and socket are removed"
        );
        assert!(
            body.contains("settle_the_holder_record(pid)")
                && body.contains("clear_stale_holder_records_after_restart(&seat)"),
            "both holder outcomes verify the record (and, for an absent holder, the endpoint)"
        );
        assert!(
            body.contains("HolderEndpoint::capture()")
                && body.contains("remove_if_unchanged(&seat)"),
            "the endpoint is removed only while it is still the file seen before the end"
        );
        // issue #16, r15 review (finding 5): the endpoint and the orphan
        // holders are observed BEFORE the transport/worker waits, and the
        // tail re-verifies that set instead of enumerating again.
        assert!(
            body.find("HolderEndpoint::capture()").unwrap()
                < body.find("restart_transport_step(").unwrap(),
            "the endpoint identity predates the waits: {body}"
        );
        assert!(
            body.find("orphan_holder_snapshots()").unwrap()
                < body.find("restart_transport_step(").unwrap(),
            "the orphan-holder set predates the waits: {body}"
        );
        assert!(
            body.contains("kill_confirmed_orphan_holders(&first_orphan_holders)")
                && !body.contains("kill_orphan_holders()"),
            "the tail does not re-enumerate holders: {body}"
        );
        // issue #16, r16 review (finding 3): the tail re-checks the CURRENT
        // holder registration and stops the restart on a refusal — before
        // the spawn.
        let tail = body
            .find("kill_confirmed_orphan_holders(&first_orphan_holders)")
            .unwrap();
        let spawn = body.find("start_daemon_background").unwrap();
        assert!(tail < spawn, "the orphan-holder tail runs before the spawn");
        assert!(
            body[tail..spawn].contains("std::process::exit(1)"),
            "a holder that registered after the first look stops the restart: {body}"
        );
        // issue #16, r16 review (finding 1): the transport sweep uses the
        // first-look set, checks the CURRENT records, and stops the restart
        // before the worker sweep, the holder and the spawn.
        assert!(
            body.find("orphan_transport_snapshots()").unwrap()
                < body.find("restart_transport_step(").unwrap(),
            "the orphan-transport set predates the transport/worker waits: {body}"
        );
        assert!(
            body.contains("kill_confirmed_orphan_transports(")
                && !body.contains("kill_orphan_daemons(tracked)"),
            "the transport sweep does not re-enumerate: {body}"
        );
        let transport_sweep = body.find("kill_confirmed_orphan_transports(").unwrap();
        assert!(
            transport_sweep < body.find("sweep_stale_slot_worker").unwrap()
                && transport_sweep < body.find("crate::runtime::holder_after_wait").unwrap(),
            "the transport sweep stops the restart before the worker and the holder: {body}"
        );
        assert!(
            body[transport_sweep..body.find("sweep_stale_slot_worker").unwrap()]
                .contains("std::process::exit(1)"),
            "a registration that appeared after the first look stops the restart: {body}"
        );
        // issue #16, codex round 13 (finding 5): the endpoint is removed
        // under the holder's seat, and that guard is taken before the
        // orphan sweep and the spawn.
        assert!(
            body.contains("take_holder_seat_for_restart()"),
            "the cleanup tail holds the holder's seat"
        );
        assert!(
            body.find("crate::runtime::holder_look()").unwrap()
                < body.find("clear_stale_holder_records_after_restart").unwrap(),
            "the holder look comes before the holder's records are touched"
        );
        assert!(
            body.find("detach_from_holder_lifecycle()").unwrap()
                < body.find("target.end(\"holder\")").unwrap(),
            "restart must ignore SIGHUP/SIGPIPE and detach before stopping the pty-holder"
        );
    }

    #[cfg(unix)]
    #[test]
    fn detach_from_holder_lifecycle_child_helper() {
        let Some(ready_path) = std::env::var_os("OMT_TEST_HUP_READY") else {
            return;
        };
        let go_path = std::env::var_os("OMT_TEST_HUP_GO").unwrap();
        let done_path = std::env::var_os("OMT_TEST_HUP_DONE").unwrap();
        super::detach_from_holder_lifecycle();
        std::fs::write(&ready_path, "ready").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !std::path::Path::new(&go_path).exists() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for go marker");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Stdout/stderr pipes are closed by parent before sending SIGHUP;
        // these writes hit EPIPE and must neither kill nor panic.
        super::write_stdout_line("holder stopped after hup");
        super::write_stderr_line("stderr line after hup");
        std::fs::write(&done_path, "survived").unwrap();
        // Exit immediately so libtest's own println! summary does not hit EPIPE.
        std::process::exit(0);
    }

    #[cfg(unix)]
    #[test]
    fn detach_from_holder_lifecycle_survives_sighup_and_broken_stdio() {
        let dir = tempfile::TempDir::new().unwrap();
        let ready = dir.path().join("ready");
        let go = dir.path().join("go");
        let done = dir.path().join("done");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "daemon_ctl::daemon_launch_tests::detach_from_holder_lifecycle_child_helper",
                "--nocapture",
            ])
            .env("OMT_TEST_HUP_READY", &ready)
            .env("OMT_TEST_HUP_GO", &go)
            .env("OMT_TEST_HUP_DONE", &done)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn helper child");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "helper did not become ready");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Close both pipe read ends so the child's stdout/stderr writes hit EPIPE,
        // then deliver SIGHUP just like a closing PTY master does.
        drop(child.stdout.take());
        drop(child.stderr.take());
        let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGHUP) };
        assert_eq!(rc, 0, "failed to send SIGHUP to helper child");
        std::fs::write(&go, "go").unwrap();
        let status = child.wait().expect("wait helper child");
        assert!(status.success(), "child died or panicked on SIGHUP/EPIPE: {status}");
        assert_eq!(
            std::fs::read_to_string(&done).expect("marker written after SIGHUP/EPIPE"),
            "survived"
        );
    }

    #[test]
    fn restart_sweeps_stale_slot_worker_before_spawning_and_reports_bootstrap_log() {
        let src = include_str!("daemon_ctl.rs");
        let body_start = src.find("pub(crate) fn cmd_daemon_restart").unwrap();
        let body_end = src[body_start..]
            .find("\n}\n")
            .map(|i| body_start + i)
            .unwrap_or(src.len());
        let body = &src[body_start..body_end];
        assert!(
            body.contains("sweep_stale_slot_worker(first_worker.snapshot(), tracked_snapshot)"),
            "must sweep the stale slot worker (worker.pid)"
        );
        assert!(
            body.find("sweep_stale_slot_worker").unwrap()
                < body.find("start_daemon_background").unwrap(),
            "stale-worker sweep must happen BEFORE spawning the new daemon"
        );
        // issue #16, r15 review (finding 3): the worker's identity is read
        // before the transport ends, and a start conflict stops the restart
        // BEFORE the holder is touched.
        assert!(
            body.find("crate::runtime::slot_worker_observation()").unwrap()
                < body.find("restart_transport_step(").unwrap(),
            "the first worker look is recorded before the transport is ended: {body}"
        );
        assert!(
            body.find("sweep_stale_slot_worker").unwrap()
                < body.find("crate::runtime::holder_after_wait").unwrap(),
            "the worker sweep stops the restart before the holder is handled: {body}"
        );
        // issue #16, r14 review (finding 2): the sweep answers whether the
        // worker is confirmed gone; an unknown worker keeps its record and
        // stops the restart before the holder cleanup and the spawn.
        let sweep = body
            .find("sweep_stale_slot_worker(first_worker.snapshot(), tracked_snapshot)")
            .expect("the sweep is called");
        assert!(
            body[sweep..].contains("std::process::exit(1)"),
            "an unconfirmed worker sweep stops the restart: {body}"
        );
        let helper_start = src
            .find("pub(crate) fn wait_daemon_ready_or_report")
            .unwrap();
        let helper = &src[helper_start..];
        assert!(
            helper.contains("autostart_log_path"),
            "the timeout report must point at the slot bootstrap log"
        );
        assert!(
            helper.contains("tail_lines"),
            "the timeout report must include the bootstrap log tail"
        );
    }
}

#[cfg(test)]
mod holder_record_tests {
    use crate::runtime::HolderRecord::{Gone, Holder, Other, Unreadable};

    #[test]
    fn status_reports_a_stale_record_and_removes_nothing() {
        let line = |record| super::holder_record_line(record, Some("1.9.11"));
        assert_eq!(line(Gone(None)), "PTY holder not running");
        assert!(
            line(Gone(Some(4242))).contains("PTY holder not running (stale pid file, was 4242)"),
            "a record naming a process that is certainly gone is stale"
        );
        // Everything else says what could not be told, keeps the record,
        // and names what rebuilding costs.
        let unreadable = line(Unreadable("names no process"));
        for part in ["its record names no process", "cannot be told", "NOT removed", "omtc restart", "live sessions are lost"] {
            assert!(unreadable.contains(part), "{part:?} is missing from: {unreadable}");
        }
        let foreign = line(Other(4242, "is alive but cannot be verified to be the pty-holder"));
        for part in ["names pid 4242", "cannot be verified to be the pty-holder", "Nothing was changed", "omtc restart"] {
            assert!(foreign.contains(part), "{part:?} is missing from: {foreign}");
        }
        for kept in [&unreadable, &foreign] {
            assert!(!kept.contains("not running"), "{kept}: nothing claims no holder runs");
        }
        // A holder that came up between two reads is reported as running.
        assert!(
            line(Holder(9)).starts_with("PTY holder running (pid 9); "),
            "it is running, with the note about its version"
        );

        // …and the command removes nothing at all: neither record.
        let src = include_str!("daemon_ctl.rs");
        let production = src.split("#[cfg(test)]\nmod daemon_launch_tests").next().unwrap();
        let list = production
            .split("pub(crate) fn cmd_daemon_list(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("cmd_daemon_list is in this file");
        for removal in ["remove_file(", "remove_pid_file", "remove_record"] {
            assert!(
                !list.contains(removal),
                "`omtc status` reports and removes nothing ({removal}): {list}"
            );
        }
    }
}

#[cfg(test)]
mod holder_age_tests {
    use super::holder_age_note;

    #[test]
    fn status_points_out_a_holder_older_than_this_binary() {
        let current = omt_common::version::HOLDER;
        assert_eq!(holder_age_note(Some(current)), None, "current: nothing to add");
        let (major_minor, patch) = current.rsplit_once('.').expect("holder patch version");
        let newer = format!(" {major_minor}.{}\n", patch.parse::<u32>().expect("numeric patch") + 1);
        assert_eq!(holder_age_note(Some(&newer)), None, "newer: nothing either");
        let old = holder_age_note(Some("1.9.11")).expect("the previous holder line is pointed out");
        for part in ["HOLDER 1.9.11", &format!("older than this omtc's {}", omt_common::version::HOLDER), "predates holder-side IPC authentication", "omtc restart", "interrupts the sessions"] {
            assert!(old.contains(part), "{part:?} is missing from: {old}");
        }
        // issue #16, codex round 6: kept sessions mean the holder-side
        // fixes are not in yet — the status line says so too.
        for part in ["sessions in it are kept", "security fixes included", "takes effect only after `omtc restart`"] {
            assert!(old.contains(part), "{part:?} is missing from: {old}");
        }

        // issue #16, codex round 6 (P2): KNOWN below the floor is the one
        // case that is told it cannot be connected to.
        let too_old = holder_age_note(Some("1.9.10")).expect("pointed out");
        for part in [
            "HOLDER 1.9.10",
            &format!("supports holders back to {}", omt_common::version::HOLDER_COMPATIBLE_SINCE),
            "on Windows",
            "cannot connect to this one",
            "omtc restart",
        ] {
            assert!(too_old.contains(part), "{part:?} is missing from: {too_old}");
        }
        // issue #16, codex round 7: a holder an upgrade kept TOGETHER WITH
        // ITS TRANSPORT is pointed out the same way as a kept one — the
        // sessions are kept, and the holder-side fixes are not in until it
        // is restarted. The words used to stop at "cannot connect".
        let kept = [
            "the sessions in it are kept",
            "security fixes included",
            "takes effect only after `omtc restart`",
            "interrupts the sessions open then",
        ];
        for part in kept {
            assert!(too_old.contains(part), "{part:?} is missing from: {too_old}");
        }
        for (unreadable, shown) in [
            (None, "<unknown>"),
            (Some(""), "<unknown>"),
            (Some("   "), "<unknown>"),
            (Some("very old"), "very old"),
            (Some("1.10"), "1.10"),
        ] {
            let note = holder_age_note(unreadable).expect("pointed out all the same");
            assert!(
                note.contains(&format!("HOLDER {shown}: no version")),
                "{unreadable:?}: {note}"
            );
            for part in [
                "no version this omtc can read",
                "ask the holder to prove its identity",
                "cannot prove",
                "on Windows",
                "omtc restart",
            ] {
                assert!(note.contains(part), "{unreadable:?}: {part:?} is missing from: {note}");
            }
            // issue #16, codex round 7 (P2): no age is inferred for a
            // version nobody can read — "cannot prove" is not "older than
            // the floor".
            assert!(
                !note.contains("older than"),
                "{unreadable:?}: no age for an unknown version: {note}"
            );
            // …and so is one whose version cannot be read (codex round 7).
            for part in [
                "the sessions in it are kept",
                "security fixes included",
                "takes effect only after `omtc restart`",
            ] {
                assert!(note.contains(part), "{unreadable:?}: {part:?} is missing from: {note}");
            }
            // Not a known-too-old holder: the status must not claim it
            // cannot be connected to, only Windows cannot connect to one
            // that fails to prove itself.
            assert!(
                !note.contains("cannot connect to this one") && !note.contains("supports holders back to"),
                "{unreadable:?}: {note}"
            );
            assert!(!note.contains("cannot work with"), "{unreadable:?}: {note}");
        }
    }
}

/// `omtc status` reports a lost transport pid file and writes NOTHING
/// (issue #16, codex round 10, finding 7): re-registration belongs to
/// `omtc start`. The whole chain is driven — the status body runs over the
/// real scan, with only the registration grace shortened for the young
/// stand-in.
#[cfg(all(test, target_os = "linux"))]
mod status_report_tests {
    use super::*;

    /// An `omtc start`-shaped process of `home`'s instance: argv
    /// `[omtc, start]` (so both the pgrep text and the argv gate admit it),
    /// alive while its stdin stays open.
    fn transport_shaped(home: &Path) -> std::process::Child {
        std::fs::write(home.join("start"), "read -r __\n").unwrap();
        std::process::Command::new("bash")
            .args(["-c", "exec -a omtc bash start"])
            .current_dir(home)
            .env("HOME", home)
            .env_remove("OMT_DIR")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("a transport-shaped stand-in")
    }

    #[test]
    fn status_reports_a_lost_pid_file_and_writes_nothing() {
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        let omt = temp.path().join(".omt");
        std::fs::create_dir_all(&omt).unwrap();
        let mut child = transport_shaped(temp.path());
        temp_env::with_vars(
            [
                ("HOME", Some(temp.path().to_str().unwrap())),
                ("OMT_DIR", None),
                // The stand-in is young; for this test it counts as a
                // survivor past the production registration grace.
                ("OMT_TEST_REGISTRATION_GRACE_MS", Some("0")),
            ],
            || {
                // Wait out the fork→exec window: until then the child's
                // cmdline is still the test binary's, not `[omtc, start]`.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    match crate::runtime::assess_transport_state() {
                        TransportHeal::Reregister(pid) if pid == child.id() => break,
                        other if std::time::Instant::now() >= deadline => {
                            panic!("the stand-in was never scanned as the one survivor: {other:?}")
                        }
                        _ => std::thread::sleep(std::time::Duration::from_millis(20)),
                    }
                }
                // The real status entry, over that state.
                cmd_daemon_list();
                assert!(
                    !omt.join("terminal.pid").exists(),
                    "status only reports — it must not re-register the transport's record"
                );
            },
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_status_path_never_re_registers() {
        let src = include_str!("daemon_ctl.rs");
        let production = src.split("#[cfg(all(test").next().unwrap();
        assert!(!production.contains("reregister_lost_pid_file"));
        assert!(production.contains("`omtc start`"));
    }

    #[cfg(unix)]
    #[test]
    fn restart_removes_the_holder_endpoint_only_while_it_is_the_same_file() {
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
        temp_env::with_var("HOME", Some(temp.path()), || {
            let socket = holder::holder_socket_path();
            let other = temp.path().join(".omt/other");
            // The cleanup tail holds the holder's seat, as the caller does.
            let seat = crate::holder_seat::SeatLock::try_take().expect("the seat is free");

            std::fs::write(&socket, "the holder's socket path").unwrap();
            HolderEndpoint::capture()
                .remove_if_unchanged(&seat)
                .expect("an unchanged endpoint is removed");
            assert!(!socket.exists(), "an unchanged endpoint is removed");

            // Captured, then replaced by a file that is not the one seen:
            // the CLAIM finds the successor and puts it back; the restart
            // stops instead of unlinking what arrived at the path.
            std::fs::write(&socket, "before").unwrap();
            let endpoint = HolderEndpoint::capture();
            std::fs::write(&other, "successor").unwrap();
            std::fs::rename(&other, &socket).unwrap();
            let refused = endpoint
                .remove_if_unchanged(&seat)
                .expect_err("a successor's endpoint is not removed");
            assert!(refused.contains("changed hands"), "{refused}");
            assert_eq!(
                std::fs::read_to_string(&socket).unwrap(),
                "successor",
                "an endpoint that changed hands is not the restart's to remove"
            );
            assert_eq!(
                std::fs::read_dir(temp.path().join(".omt"))
                    .unwrap()
                    .filter_map(|entry| entry.ok())
                    .filter(|entry| entry.file_name().to_string_lossy().contains(".removed-by-"))
                    .count(),
                0,
                "the claim was put back, not left under its private name"
            );

            // A successor that lands AT THE PATH between the capture and
            // the claim is handled the same way: the claim reads what it
            // actually took, not what was there earlier.
            std::fs::remove_file(&socket).unwrap();
            std::fs::write(&socket, "before").unwrap();
            let endpoint = HolderEndpoint::capture();
            std::fs::write(&other, "landed in between").unwrap();
            std::fs::rename(&other, &socket).unwrap();
            assert!(endpoint.remove_if_unchanged(&seat).is_err());
            assert_eq!(
                std::fs::read_to_string(&socket).unwrap(),
                "landed in between",
                "the file the claim took is put back when it is not the captured one"
            );

            // Nothing was there when the endpoint was captured, and a file
            // appears later: not removed, and NOT read as "still absent"
            // either — it may be a successor that just published (issue
            // #16, r14 review, finding 4).
            std::fs::remove_file(&socket).unwrap();
            let endpoint = HolderEndpoint::capture();
            std::fs::write(&socket, "appeared later").unwrap();
            let refused = endpoint
                .remove_if_unchanged(&seat)
                .expect_err("an endpoint that appeared after the capture stops the restart");
            assert!(refused.contains("appeared"), "{refused}");
            assert_eq!(
                std::fs::read_to_string(&socket).unwrap(),
                "appeared later",
                "an endpoint that appeared after the capture is left alone"
            );
            // Still absent when the removal runs: nothing to do.
            std::fs::remove_file(&socket).unwrap();
            let endpoint = HolderEndpoint::capture();
            endpoint
                .remove_if_unchanged(&seat)
                .expect("an absent endpoint that stayed absent");
            drop(seat);
        });
    }
}
