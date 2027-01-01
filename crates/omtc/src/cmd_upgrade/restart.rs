use super::*;

/// The roles that were running when the upgrade looked — what
/// `--restart-holder` was authorized to end, and what it is to bring back
/// (issue #16, codex round 8, P2). Kept apart from WHICH of the old
/// processes still need ending: a role whose process ended on its own is
/// still a role to restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Roles {
    pub(super) holder: bool,
    pub(super) transport: bool,
}

/// `--restart-holder`: end the holder — and, if one runs, the transport
/// with it — and let the installed binary start them afresh. The snapshots
/// were re-checked right before this call ([`rechecked_holder`] /
/// [`rechecked_daemon`]); here each target is PINNED first, so the signals
/// land on the snapshotted instances even across the waits in between
/// (issue #16, codex round 7, P1) — through a pidfd on Linux, through the
/// one process handle it was verified on on Windows, and on a platform
/// that can pin nothing the restart refuses and ends nothing (codex round
/// 8, P1). The records of what it ended go only while they still name it
/// (codex round 8, P1). The verdict says whether the runtime really came
/// back ([`RuntimeSwap`]) — printed words used to be all a failure left
/// behind, and the upgrade exited 0 all the same (codex round 7, P2).
/// What is to come back is `promised` — the roles of the ORIGINAL
/// snapshots ([`Roles`]); `holder` and `daemon` are the old processes
/// that still need ending (codex round 8, P2).
pub(super) fn restart_the_holder(
    promised: Roles,
    holder: Option<crate::runtime::ProcessSnapshot>,
    daemon: Option<crate::runtime::ProcessSnapshot>,
    worker: Option<crate::runtime::ProcessSnapshot>,
    exec_path: &std::path::Path,
) -> RuntimeSwap {
    // EVERY role that may be ended is pinned BEFORE the first end (issue
    // #16, codex round 10, finding 6): the worker of the first look used to
    // be pinned only after the transport and the holder were already ended,
    // so a worker record that changed hands while the installed binary was
    // being asked was found after the sessions were gone. A pin that cannot
    // be had ends nothing.
    let holder_target = match pin_or_leave(&holder, crate::runtime::Role::Holder) {
        Ok(target) => target,
        Err(swap) => return swap,
    };
    let daemon_target = match pin_or_leave(&daemon, crate::runtime::Role::Transport) {
        Ok(target) => target,
        Err(swap) => return swap,
    };
    // The worker is only acted on when a transport is to be brought back;
    // pinned here all the same, before anything ends.
    let worker_target = if promised.transport {
        match pin_or_leave(&worker, crate::runtime::Role::SlotWorker) {
            Ok(target) => target,
            Err(swap) => return swap,
        }
    } else {
        None
    };
    // A role the first look found ABSENT is read once more before the first
    // end (issue #16, codex round 11, finding 1): the installed binary was
    // asked in between, and another start may have registered in that time.
    // The old runtime then stays as it is — ending the transport and the
    // holder the look DID see would take the user's sessions away from a
    // start that is already in progress. Pin already covers the roles the
    // look saw; the check before the start (no_other_start_is_in_progress)
    // still covers what changes while the ends are under way.
    let mut appeared: Vec<(&'static str, crate::runtime::SnapshotLook)> = Vec::new();
    if holder.is_none() {
        appeared.push(("pty-holder", crate::runtime::holder_look()));
    }
    if daemon.is_none() {
        appeared.push(("transport", crate::runtime::daemon_look()));
    }
    if worker.is_none() {
        appeared.push(("launcher's worker", crate::runtime::slot_worker_look()));
    }
    if let Err(reason) = no_new_role_since_the_first_look(&appeared) {
        eprintln!(
            "[self-update] the restart was NOT carried out: {reason} — nothing was ended. \
             Re-run `omtc upgrade --restart-holder` (or `omtc restart`) once you know what \
             is running."
        );
        return RuntimeSwap::Incomplete(format!(
            "the restart was not carried out ({reason}); nothing was ended"
        ));
    }
    // Protect `omtc upgrade --restart-holder` when run inside an OMT PTY session
    // owned by the holder we are about to stop.
    crate::daemon_ctl::detach_from_holder_lifecycle();
    #[cfg(target_os = "macos")]
    let mut paused_launch_agent = if promised.transport {
        crate::autostart::pause_user_launch_agent_for_restart(exec_path)
    } else {
        None
    };
    let mut ended: Vec<&'static str> = Vec::new();
    if let Some(target) = &daemon_target {
        let snapshot = daemon.as_ref().expect("a pin names a snapshot");
        match target.end("transport") {
            crate::runtime::EndResult::StillThere => {
                eprintln!(
                    "transport (pid {}) did not die; \
                     not starting a competing daemon — run `omtc status`.{}",
                    snapshot.pid,
                    ended_note(&ended)
                );
                return RuntimeSwap::Incomplete(format!(
                    "the transport (pid {}) did not end, so no replacement was started next to \
                     it{}",
                    snapshot.pid,
                    ended_note(&ended)
                ));
            }
            // Not this restart's doing: it was already gone.
            crate::runtime::EndResult::AlreadyGone => {}
            crate::runtime::EndResult::Ended => ended.push("transport"),
        }
        // Its record goes only while it still names the transport that was
        // just ended — claimed first, then deleted (issue #16, codex round
        // 8, P1). A transport that registered while this one took to go
        // wrote ITS record at this very path, and a plain unlink removed it.
        // The result is CONSUMED (round 12, finding 6): a record that could
        // not be read, could not be claimed, or could not be put back may
        // leave no record at the path, and re-reading that as "nothing is
        // running" starts a second transport.
        if let Err(reason) =
            crate::runtime::settle_the_transport_record(snapshot.pid)
        {
            eprintln!(
                "[self-update] the restart was NOT carried out: {reason} — no transport was \
                 started next to it.{}",
                ended_note(&ended)
            );
            return RuntimeSwap::Incomplete(format!(
                "the restart was not carried out ({reason}); no transport was started{}",
                ended_note(&ended)
            ));
        }
    }
    // No holder to end (none ran, or the one that ran ended on its own):
    // gone, as far as this restart is concerned.
    let holder_gone = match &holder_target {
        Some(target) => match target.end("pty-holder") {
            crate::runtime::EndResult::StillThere => false,
            crate::runtime::EndResult::AlreadyGone => true,
            crate::runtime::EndResult::Ended => {
                ended.push("pty-holder");
                true
            }
        },
        None => true,
    };
    let replacement = replacement_to_start(promised, holder_gone);
    if replacement == Replacement::Nothing && !holder_gone {
        // Reached when the holder did not end (one that ended is replaced
        // below): with no transport to start, the holder that is still
        // there keeps its records, and nothing is started next to it.
        crate::cli_util::write_stderr_line(format_args!(
            "[self-update] pty-holder (pid {}) did not end; nothing was started \
             next to it and its records were left in place — run `omtc status`.{}",
            holder_target.as_ref().map(crate::runtime::RestartTarget::pid).unwrap_or_default(),
            ended_note(&ended)
        ));
        return RuntimeSwap::Incomplete(format!(
            "the pty-holder (pid {}) did not end, and nothing was started next to it{}",
            holder_target.as_ref().map(crate::runtime::RestartTarget::pid).unwrap_or_default(),
            ended_note(&ended)
        ));
    }
    // The holder's record likewise — and only once its holder is gone: one
    // that did not end keeps it. The socket and the version record are not
    // touched at all. They used to be removed unconditionally here, and a
    // holder that registered in the meantime — a role ABSENT from the
    // snapshots, which this restart never re-reads — lost its endpoint to
    // that. A holder removes its own socket when it stops, the next one
    // unlinks what a killed one left before it binds, and the version
    // record is only ever read next to a holder that is running.
    //
    // A successor that registered while the old holder's record was being
    // settled is not "another start got there first" when the rebuild owes
    // ONLY a holder (issue #16, r13 review, `holder 接任与退出码`): its
    // record is kept, and the endpoint verification below decides whether
    // it took over. With a transport owed too, a live holder in the old
    // one's place still means another start is under way, and nothing is
    // started next to it.
    let mut successor = None;
    let holder_record = if let (Some(target), true) = (&holder_target, holder_gone) {
        if replacement == Replacement::Holder {
            match crate::runtime::settle_the_holder_record_keeping_a_successor(target.pid()) {
                Ok(found) => {
                    successor = found;
                    Ok(())
                }
                Err(reason) => Err(reason),
            }
        } else {
            crate::runtime::settle_the_holder_record(target.pid())
        }
    } else {
        Ok(())
    };
    if let Err(reason) = holder_record {
        crate::cli_util::write_stderr_line(format_args!(
            "[self-update] the restart was NOT carried out: {reason} — no holder was started \
             next to it.{}",
            ended_note(&ended)
        ));
        return RuntimeSwap::Incomplete(format!(
            "the restart was not carried out ({reason}); no holder was started{}",
            ended_note(&ended)
        ));
    }
    match replacement {
        Replacement::Transport => {
            // The slot bootstrap refuses to hand off while worker.pid names a
            // live process, and its failures are invisible here — the worker
            // of THIS look has to go, or the restart turns into a silent
            // no-op (win incident 2026-09-14). Only that one (issue #16,
            // codex round 9, finding 4): a worker that registered while the
            // upgrade was busy is some other start's, and is reported, not
            // ended. The transport brings its own holder up; its readiness IS
            // its record (wait_daemon_ready polls it).
            if let Err(reason) =
                end_slot_worker(worker_target.as_ref(), worker.as_ref(), daemon.as_ref(), &mut ended)
            {
                crate::cli_util::write_stderr_line(format_args!(
                    "[self-update] the restart was NOT carried out: {reason} — nothing was \
                     started next to it. `omtc status` shows what is running; re-run \
                     `omtc upgrade --restart-holder` (or `omtc restart`) once you know.{}",
                    ended_note(&ended)
                ));
                return RuntimeSwap::Incomplete(format!(
                    "the restart was not carried out ({reason}); no transport was started{}",
                    ended_note(&ended)
                ));
            }
            // The records are read once more right before the start (issue
            // #16, codex round 10, finding 6): a worker that registered
            // while this restart ran is another start's, and a transport
            // record that appeared means one is already starting — either
            // way a second one is not started over it.
            if let Err(reason) = no_other_start_is_in_progress() {
                crate::cli_util::write_stderr_line(format_args!(
                    "[self-update] no transport was started: {reason}. The roles this \
                     restart had already ended stay ended; `omtc status` shows what runs \
                     now.{}",
                    ended_note(&ended)
                ));
                return RuntimeSwap::Incomplete(format!(
                    "no transport was started ({reason}); what this restart ended stays \
                     ended{}",
                    ended_note(&ended)
                ));
            }
            #[cfg(target_os = "macos")]
            if let Some(ref mut guard) = paused_launch_agent {
                guard.restore();
            }
            if let Err(error) = try_start_daemon_background_with_exec(exec_path) {
                crate::cli_util::write_stderr_line(format_args!(
                    "[self-update] could not start the new transport: {error}.{}",
                    ended_note(&ended)
                ));
                return RuntimeSwap::Incomplete(format!(
                    "the new transport could not be started ({error}){}",
                    ended_note(&ended)
                ));
            }
            let expected_version = installed_binary_version(exec_path)
                .unwrap_or_else(crate::current_client_version);
            match wait_daemon_ready_or_report_for_version(RESTART_READY_TIMEOUT, &expected_version) {
                Some(new_pid) => {
                    crate::cli_util::write_stderr_line(format_args!(
                        "[self-update] transport restarted (pid {new_pid})"
                    ));
                    RuntimeSwap::Complete
                }
                None => RuntimeSwap::Incomplete(format!(
                    "the transport did not become ready within {:?}; `omtc status` and the \
                     logs named above show how far it got{}",
                    RESTART_READY_TIMEOUT,
                    ended_note(&ended)
                )),
            }
        }
        // Only a holder was running (issue #16, codex round 6: the restart
        // used to stop it and start nothing). Its replacement comes from the
        // INSTALLED binary, through the one start every holder comes from:
        // the seat and the endpoint are asked BEFORE anything is spawned
        // (`runtime::start_holder_with`, issue #16, codex round 9), so a
        // holder that came up since the snapshot — recorded or not — is
        // never started over. Either way what answers is VERIFIED before the
        // rebuild is called complete (issue #16, codex rounds 7 and 8, P2).
        Replacement::Holder => {
            if let Some(pid) = successor {
                // It registered while the old holder's record was being
                // settled; no start is made next to it. The same endpoint
                // verification as the "answering already" path says
                // whether it really took over — a record naming no pid, one
                // that does not check out, or a silent endpoint still fails
                // the rebuild.
                crate::cli_util::write_stderr_line(format_args!(
                    "[self-update] a pty-holder registered while the upgrade ran (pid {pid}) — \
                     no other was started; checking that it is the holder that answers."
                ));
                holder_verdict(None, &ended)
            } else {
                match crate::runtime::start_holder_from(exec_path) {
                    Ok(crate::runtime::HolderStart::Started { pid, .. }) => {
                        crate::cli_util::write_stderr_line(format_args!(
                            "[self-update] started the new pty-holder from the installed omtc (pid {pid})"
                        ));
                        holder_verdict(Some(pid), &ended)
                    }
                    // Nothing was started: a holder was answering already when
                    // the seat was asked for — it came up while the upgrade ran.
                    Ok(crate::runtime::HolderStart::Answering(_)) => {
                        crate::cli_util::write_stderr_line(
                            "[self-update] a pty-holder is answering already — it came up while the \
                             upgrade ran, so no other was started; checking that it is the holder \
                             that answers.",
                        );
                        holder_verdict(None, &ended)
                    }
                    Err(e) => {
                        crate::cli_util::write_stderr_line(format_args!(
                            "[self-update] could not start the new pty-holder: {e}. The next `omtc` \
                             command that needs one starts it.{}",
                            ended_note(&ended)
                        ));
                        RuntimeSwap::Incomplete(format!(
                            "the new pty-holder did not start or never answered ({e}){}",
                            ended_note(&ended)
                        ))
                    }
                }
            }
        }
        Replacement::Nothing => RuntimeSwap::Complete,
    }
}

/// What the endpoint says about the rebuild (issue #16, codex rounds 7 and
/// 8, P2). The restart verifies its replacement instead of assuming it:
/// whoever is behind the endpoint must be, verifiably, a live pty-holder of
/// this installation holding that endpoint (`runtime::endpoint_holder_is`).
/// Whether it is the process this restart started (`started`) or another
/// one is then said as it is. A record that is missing or names no pid, or
/// a number that does not check out, is no success and no takeover: the
/// rebuild is incomplete.
pub(super) fn holder_verdict(started: Option<u32>, ended: &[&'static str]) -> RuntimeSwap {
    use crate::runtime::EndpointHolder;
    match crate::runtime::endpoint_holder() {
        EndpointHolder::Named(recorded) => match crate::runtime::endpoint_holder_is(recorded) {
            Ok(()) if started == Some(recorded) => RuntimeSwap::Complete,
            Ok(()) => {
                crate::cli_util::write_stderr_line(format_args!(
                    "[self-update] the pty-holder that answers (pid {recorded}) was not \
                     started by this restart: another omtc got there first. It is verified \
                     to be a holder of this installation.{}",
                    ended_note(ended)
                ));
                RuntimeSwap::AnotherHolderTookOver { recorded }
            }
            Err(why) => RuntimeSwap::Incomplete(format!(
                "a holder answers, but {why}{}",
                ended_note(ended)
            )),
        },
        EndpointHolder::Unrecorded => RuntimeSwap::Incomplete(format!(
            "a pty-holder answers, but its record names no pid — which holder it is cannot \
             be verified{}",
            ended_note(ended)
        )),
        EndpointHolder::Silent => RuntimeSwap::Incomplete(format!(
            "the pty-holder's endpoint does not answer{}",
            ended_note(ended)
        )),
    }
}

/// End the launcher's worker the upgrade's FIRST look snapshotted — and
/// nothing else (issue #16, codex round 9, finding 4), through the pin
/// taken before anything was ended (round 10, finding 6).
///
/// The sweep this replaces read `worker.pid` again here, after the
/// transport's end: a worker that registered in between — some other
/// start's — was alive, not the tracked transport, and running from the
/// slot, so all three of its tests passed and it was killed by its number
/// and its record removed by path. The record is read here too, but only
/// as EVIDENCE: a record that no longer names the snapshotted worker
/// means the worker moved on, and that one is left alone. A record that is
/// GONE authorizes nothing either (round 12, finding 1): the pinned
/// process itself is asked whether it has exited, and only a confirmed
/// exit lets the restart carry on.
/// `ended_as_transport` is the worker that WAS the transport, by INSTANCE
/// (round 10, finding 6): a recycled number is not the same process, and
/// the record cleanup's answer is no longer dropped — a record that
/// changed hands stops the start instead of being read as "cleaned".
fn end_slot_worker(
    target: Option<&crate::runtime::RestartTarget>,
    worker: Option<&crate::runtime::ProcessSnapshot>,
    ended_as_transport: Option<&crate::runtime::ProcessSnapshot>,
    ended: &mut Vec<&'static str>,
) -> Result<(), String> {
    let Some(snapshot) = worker else {
        return Ok(());
    };
    if ended_as_transport.is_some_and(|transport| same_process_instance(snapshot, transport)) {
        // The transport's end already ended it; only its record is left.
        return clean_worker_record(snapshot.pid);
    }
    let Some(target) = target else {
        return Err(format!(
            "the launcher's worker (pid {}) could not be pinned before anything was ended",
            snapshot.pid
        ));
    };
    // The pin was taken before the transport's and the holder's ends — two
    // waits ago. Read the record once more before ending the worker: a
    // record that changed hands in between is another start's worker, and
    // ending the one this restart pinned would take it away from that
    // start (issue #16, codex round 11, finding 1). A record that is GONE
    // does not authorize the end either (issue #16, codex round 12,
    // finding 1): the pin proves which process this restart verified, not
    // that the record still grants ending it. The pinned process itself is
    // asked whether it is still there; only a confirmed exit lets the
    // restart carry on.
    let record = crate::runtime::Role::SlotWorker.record_path();
    match worker_record_standing(&record, snapshot.pid) {
        WorkerRecord::NamesIt => {}
        WorkerRecord::Gone => {
            return match target.exit_state() {
                crate::runtime::PinnedExit::Exited => {
                    // It went on its own; its record is gone already and
                    // nothing was ended by this restart.
                    Ok(())
                }
                crate::runtime::PinnedExit::Running => Err(format!(
                    "the launcher's worker (pid {}) is still running, but its record is gone, \
                     so this restart can no longer show that ending it is still allowed — the \
                     launcher's worker was NOT ended",
                    snapshot.pid
                )),
                crate::runtime::PinnedExit::Unknown(why) => Err(format!(
                    "the launcher's worker's record is gone, and whether the pinned process \
                     (pid {}) has ended could not be told ({why}) — the launcher's worker was \
                     NOT ended",
                    snapshot.pid
                )),
            };
        }
        WorkerRecord::Theirs(other) => {
            return Err(format!(
                "the launcher's worker's record changed hands before it was ended (it names \
                 pid {other} now) — another start got there first"
            ))
        }
        WorkerRecord::Unknown(why) => {
            return Err(format!(
                "whether the launcher's worker (pid {}) may still be ended could not be told \
                 ({why})",
                snapshot.pid
            ))
        }
    }
    match target.end("launcher's worker") {
        crate::runtime::EndResult::StillThere => {
            return Err(format!(
                "the launcher's worker (pid {}) did not end",
                snapshot.pid
            ))
        }
        // Ended by THIS restart: every failure after it must say so.
        crate::runtime::EndResult::Ended => ended.push("launcher's worker"),
        // It had ended on its own; this restart did not end it, so it is
        // not listed as ended by this restart (round 12, finding 6).
        crate::runtime::EndResult::AlreadyGone => {}
    }
    clean_worker_record(snapshot.pid)
}

/// Remove the worker record of a worker that is gone — and stop the start
/// when the record does not name it any more (issue #16, codex round 10,
/// finding 6): removal's `false` used to be dropped, and a record another
/// start had just written went unnoticed while a transport was started.
pub(super) fn clean_worker_record(pid: u32) -> Result<(), String> {
    use crate::runtime::{PutBack, RecordRemoval};
    let record = crate::runtime::Role::SlotWorker.record_path();
    match worker_record_standing(&record, pid) {
        WorkerRecord::Gone => Ok(()),
        WorkerRecord::NamesIt => {
            match crate::runtime::remove_record_if_it_names(&record, pid) {
                RecordRemoval::Removed | RecordRemoval::AlreadyGone => Ok(()),
                RecordRemoval::Unreadable(why) => Err(format!(
                    "the launcher's worker's record could not be read ({why}), so no \
                     transport was started over it"
                )),
                RecordRemoval::ClaimFailed(error) => Err(format!(
                    "the launcher's worker's record could not be claimed for removal \
                     ({error}), so no transport was started over it"
                )),
                // It may have removed its own record as it went; anything
                // else at the path is another start's.
                RecordRemoval::NotNamed => match worker_record_standing(&record, pid) {
                    WorkerRecord::Gone => Ok(()),
                    WorkerRecord::NamesIt => Err(format!(
                        "the launcher's worker's record (pid {pid}) could not be removed, so a \
                         transport was not started over it"
                    )),
                    WorkerRecord::Theirs(other) => Err(format!(
                        "the launcher's worker's record changed hands while it was being removed \
                         (it names pid {other} now) — another start got there first, so no \
                         transport was started"
                    )),
                    WorkerRecord::Unknown(why) => Err(format!(
                        "the launcher's worker's record could not be read after its removal \
                         ({why}), so no transport was started"
                    )),
                },
                // The record is kept somewhere else, and the claim could not
                // be put back (issue #16, codex round 11, finding 6: the
                // re-read then found the path empty and read that as a
                // clean-up it was not).
                RecordRemoval::ChangedHands(PutBack::Failed(error)) => Err(format!(
                    "the launcher's worker's record changed hands while it was being removed, \
                     and the claimed copy could not be put back ({error}) — the record is not \
                     at its path, so no transport was started"
                )),
                RecordRemoval::ChangedHands(_) => Err(
                    "the launcher's worker's record changed hands while it was being removed — \
                     another start got there first, so no transport was started"
                        .to_string(),
                ),
                RecordRemoval::StillBeingWritten(why) => Err(format!(
                    "{why}; the launcher's worker's record was left alone, so no transport \
                     was started"
                )),
            }
        }
        WorkerRecord::Theirs(other) => Err(format!(
            "the launcher's worker's record changed hands while the restart ran (it names \
             pid {other} now) — another start got there first, so no transport was started"
        )),
        WorkerRecord::Unknown(why) => Err(format!(
            "the launcher's worker's record cannot be judged ({why}), so no transport was \
             started"
        )),
    }
}

/// What `worker.pid` says when the worker it named has been ended.
pub(super) enum WorkerRecord {
    /// No record at that path.
    Gone,
    /// The record still names the worker that was ended (its own to clean).
    NamesIt,
    /// Another process is at the path.
    Theirs(u32),
    /// The record is there and cannot be parsed or read.
    Unknown(String),
}

pub(super) fn worker_record_standing(path: &std::path::Path, pid: u32) -> WorkerRecord {
    match std::fs::read_to_string(path) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(named) if named == pid => WorkerRecord::NamesIt,
            Ok(other) => WorkerRecord::Theirs(other),
            Err(_) => WorkerRecord::Unknown("it names no process".to_string()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => WorkerRecord::Gone,
        Err(error) => WorkerRecord::Unknown(format!("it cannot be read ({error})")),
    }
}

/// Whether two snapshots are the SAME process: the number alone says
/// nothing (it can be recycled); an instance on both sides and equal is
/// the proof (issue #16, codex round 10, findings 6 and 9).
pub(super) fn same_process_instance(
    one: &crate::runtime::ProcessSnapshot,
    other: &crate::runtime::ProcessSnapshot,
) -> bool {
    one.pid == other.pid && one.instance.is_some() && one.instance == other.instance
}

/// Pin `snapshot` in `role` before anything is ended; a refusal is the
/// restart's verdict already worded (issue #16, codex round 10, finding 6:
/// all three roles are pinned before the first end).
fn pin_or_leave(
    snapshot: &Option<crate::runtime::ProcessSnapshot>,
    role: crate::runtime::Role,
) -> Result<Option<crate::runtime::RestartTarget>, RuntimeSwap> {
    let Some(snapshot) = snapshot else {
        return Ok(None);
    };
    match crate::runtime::RestartTarget::pinned(snapshot, role) {
        Ok(target) => Ok(Some(target)),
        Err(reason) => {
            eprintln!(
                "[self-update] the restart was NOT carried out: {reason}. Nothing was \
                 ended. Re-run `omtc upgrade --restart-holder` (or `omtc restart`) once \
                 you know what is running."
            );
            Err(RuntimeSwap::Incomplete(format!(
                "the restart was not carried out ({reason}); nothing was ended"
            )))
        }
    }
}

/// The roles this restart has already ended, for a failure that comes
/// after them (issue #16, codex round 10, finding 6).
fn ended_note(ended: &[&'static str]) -> String {
    if ended.is_empty() {
        String::new()
    } else {
        format!(" Already ended by this restart: {}.", ended.join(", "))
    }
}

/// Read the roles the FIRST look found absent once more, right before the
/// first end (issue #16, codex round 11, finding 1). A role that registered
/// while the installed binary was asked is another start's; ending the old
/// runtime next to it loses the sessions that start is taking over. A role
/// that cannot be judged stops the restart the same way — the old runtime
/// is kept, not guessed about.
fn no_new_role_since_the_first_look(
    appeared: &[(&'static str, crate::runtime::SnapshotLook)],
) -> Result<(), String> {
    use crate::runtime::SnapshotLook;
    for (name, look) in appeared {
        match look {
            SnapshotLook::Absent => {}
            SnapshotLook::Running(snapshot) => {
                return Err(format!(
                    "a {name} (pid {}) registered while the installed omtc was being asked — \
                     another start got there first",
                    snapshot.pid
                ));
            }
            SnapshotLook::Unknown(reason) => {
                return Err(format!(
                    "whether a {name} is running could not be told ({reason})"
                ));
            }
        }
    }
    Ok(())
}

/// Read the transport and worker records once more, right before the
/// transport is started (issue #16, codex round 10, finding 6). A record
/// that is there names some other start's process — or cannot be judged at
/// all — so no second transport is started over it.
fn no_other_start_is_in_progress() -> Result<(), String> {
    for (name, look) in [
        ("launcher's worker", crate::runtime::slot_worker_look()),
        ("transport", crate::runtime::daemon_look()),
    ] {
        match look {
            crate::runtime::SnapshotLook::Absent => {}
            crate::runtime::SnapshotLook::Running(snapshot) => {
                return Err(format!(
                    "pid {} is the {name} now — another start got there first",
                    snapshot.pid
                ));
            }
            crate::runtime::SnapshotLook::Unknown(reason) => {
                return Err(format!(
                    "whether a {name} is running could not be told ({reason})"
                ));
            }
        }
    }
    Ok(())
}

/// What [`restart_the_holder`] starts once the old processes are gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Replacement {
    /// A transport was running: it is started afresh and brings its own
    /// holder up.
    Transport,
    /// Only a holder was running, and it is gone (ended here, or on its
    /// own): its replacement is started here.
    Holder,
    /// Nothing was running, or the only holder did not end (nothing is
    /// started next to it).
    Nothing,
}

/// Pure half of that choice, from the roles the upgrade PROMISED to bring
/// back ([`Roles`]) and whether the old holder is gone.
pub(super) fn replacement_to_start(promised: Roles, holder_gone: bool) -> Replacement {
    if promised.transport {
        // Whether it ended here or on its own before the restart got to
        // it: a transport was running, and one is to run again.
        Replacement::Transport
    } else if promised.holder && holder_gone {
        Replacement::Holder
    } else {
        Replacement::Nothing
    }
}
