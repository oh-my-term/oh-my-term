use super::*;

/// Kill orphan pty-holder processes not tracked by the PID file.
#[cfg(unix)]
pub(crate) fn kill_orphan_holders() {
    let tracked_pid = read_pid_file(&holder::holder_pid_path());
    kill_orphan_processes(holder_orphan_process_pattern(), tracked_pid, "pty-holder");
}

/// Snapshot only verified orphan holders at the start of an explicit restart. Later
/// arrivals are outside its scope. [`kill_confirmed_orphan_holders`] rechecks each
/// instance before signalling.
#[cfg(unix)]
pub(crate) fn orphan_holder_snapshots() -> Vec<ProcessSnapshot> {
    let tracked_pid = read_pid_file(&holder::holder_pid_path());
    scoped_orphan_candidates(holder_orphan_process_pattern(), tracked_pid, "pty-holder")
        .into_iter()
        // The scope string alone cannot prove the records are OURS: a
        // shared OMT_DIR hides a different HOME, where the holder writes
        //.
        .filter(|pid| keeps_role_records_here(*pid, Role::Holder))
        .filter_map(|pid| match snapshot_of_role(pid, holder_role_reading) {
            SnapshotLook::Running(snapshot) => Some(snapshot),
            SnapshotLook::Absent => None,
            SnapshotLook::Unknown(why) => {
                tracing::info!(
                    "orphan pty-holder (pid {pid}) is not ended: its role cannot be judged \
                     ({why})"
                );
                None
            }
        })
        .collect()
}

/// Recheck registration even with an empty candidate list. New or unreadable ownership
/// stops restart before spawn. Only original candidates still verified as the same
/// local instance may be signalled. Skip confirmed exits and replacements.
#[cfg(unix)]
pub(crate) fn kill_confirmed_orphan_holders(
    confirmed: &[ProcessSnapshot],
) -> Result<(), String> {
    kill_confirmed_orphan_holders_with(
        confirmed,
        sigkill_attempt,
        own_instance_scope,
        instance_scope_of,
    )
}

/// Check liveness and instance before inspecting scope and the writer's directory. If
/// ownership is unreadable, check the instance again. A confirmed exit or replacement
/// can be skipped. Any possibly live original stops the sweep.
#[cfg(unix)]
pub(in crate::runtime) fn kill_confirmed_orphan_holders_with(
    confirmed: &[ProcessSnapshot],
    signal: impl FnMut(u32) -> SignalAttempt,
    own_scope: impl FnOnce() -> Option<String>,
    scope_of: impl FnMut(u32) -> Option<String>,
) -> Result<(), String> {
    kill_confirmed_orphan_holders_deciding(
        confirmed,
        signal,
        own_scope,
        scope_of,
        |pid| snapshot_of_role(pid, holder_role_reading),
    )
}

/// [`kill_confirmed_orphan_holders_with`] with the ROLE reader injected
/// too, so an unreadable role can be exercised against the production
/// decision order.
#[cfg(unix)]
pub(in crate::runtime) fn kill_confirmed_orphan_holders_deciding(
    confirmed: &[ProcessSnapshot],
    mut signal: impl FnMut(u32) -> SignalAttempt,
    own_scope: impl FnOnce() -> Option<String>,
    mut scope_of: impl FnMut(u32) -> Option<String>,
    mut role_of: impl FnMut(u32) -> SnapshotLook,
) -> Result<(), String> {
    // A record anywhere means the holder slot has an owner now. Refuse
    // BEFORE the first signal — and before returning success on an empty
    // set, which would otherwise leave a registration that landed after the
    // last look unexamined.
    holder_registration_is_still_absent(None)?;
    let own_scope = own_scope();
    let mut attempted = 0usize;
    let mut delivered = 0usize;
    for expected in confirmed {
        // Re-check immediately before the signal: a registration may have
        // landed since the pre-flight. The candidate's own number gets the
        // more precise wording (its record has a registration now).
        if let Err(reason) = holder_registration_is_still_absent(Some(expected.pid)) {
            return Err(format!(
                "{reason}; {}",
                sweep_progress_note(attempted, delivered)
            ));
        }
        // A candidate that is certainly gone is no obstacle: it cannot be
        // an owner, and its pid cannot be signalled. (Liveness already
        // reads a zombie as Dead — the kernel keeps the number until it is
        // reaped.)
        if process_liveness(expected.pid) == ProcessLiveness::Dead {
            tracing::info!(
                "not ending orphan pty-holder (pid {}): it exited while the restart waited",
                expected.pid
            );
            continue;
        }
        // The START MARKER and the ROLE are separate observations (issue
        // #16, r19 review, finding 3). Only a certain death, a readably
        // different start marker, or a positively different role lets the
        // sweep skip. A role that cannot be read does not by itself mean
        // the original is gone — it used to `continue` without even asking
        // who owned the process.
        let role_now = role_of(expected.pid);
        let role_unknown = if matches!(
            role_now,
            SnapshotLook::Running(ref now) if snapshots_are_one_process(expected, now)
        ) {
            None
        } else {
            match role_now {
                SnapshotLook::Running(now) => {
                    tracing::info!(
                        "not ending orphan pty-holder (pid {}): the number now names another \
                         instance (pid {})",
                        expected.pid,
                        now.pid
                    );
                    continue;
                }
                SnapshotLook::Absent => {
                    tracing::info!(
                        "not ending orphan pty-holder (pid {}): it exited while the restart \
                         waited",
                        expected.pid
                    );
                    continue;
                }
                SnapshotLook::Unknown(why) => {
                    if !candidate_may_still_be_the_first_process(
                        expected,
                        SnapshotLook::Unknown(why.clone()),
                    ) {
                        tracing::info!(
                            "not ending orphan pty-holder (pid {}): it is no longer the first \
                             look's process",
                            expected.pid
                        );
                        continue;
                    }
                    Some(why)
                }
            }
        };
        // Ownership: the instance scope string (OMT_DIR first) AND the
        // directory this role's writer uses (the holder's rule is HOME).
        // This is read even when the role is Unknown: another
        // installation's process is skipped, and only one that may still
        // be this installation's is refused.
        match candidate_ownership(
            own_scope.as_deref(),
            scope_of(expected.pid),
            record_directory_is_ours(expected.pid, Role::Holder),
        ) {
            CandidateOwnership::Ours => {
                if let Some(why) = role_unknown {
                    return Err(format!(
                        "pty-holder (pid {}) may still be the first look's process, but its \
                         role cannot be re-verified ({why}); {}. Run `omtc status` and decide \
                         from there",
                        expected.pid,
                        sweep_progress_note(attempted, delivered)
                    ));
                }
            }
            CandidateOwnership::NotOurs(why) => {
                tracing::info!(
                    "not ending orphan pty-holder (pid {}): {why}",
                    expected.pid
                );
                continue;
            }
            CandidateOwnership::Unknown(why) => {
                // Re-examine the original before refusing: it may have
                // exited or been replaced since the instance check. The
                // start marker is read independently of the role.
                let recheck = role_of(expected.pid);
                if !candidate_may_still_be_the_first_process(expected, recheck) {
                    tracing::info!(
                        "not ending orphan pty-holder (pid {}): it is no longer the first \
                         look's process",
                        expected.pid
                    );
                    continue;
                }
                return Err(format!(
                    "whether pty-holder (pid {}) still belongs to this installation cannot be \
                     told ({why}); {}. Run `omtc status` and decide from there",
                    expected.pid,
                    sweep_progress_note(attempted, delivered)
                ));
            }
        }
        tracing::warn!("killing orphan pty-holder (pid {})", expected.pid);
        attempted += 1;
        match signal(expected.pid) {
            SignalAttempt::Sent => delivered += 1,
            SignalAttempt::Gone => tracing::info!(
                "orphan pty-holder (pid {}) was already gone when its signal was attempted",
                expected.pid
            ),
            SignalAttempt::Failed(error) => tracing::warn!(
                "could not signal orphan pty-holder (pid {}): {error}",
                expected.pid
            ),
        }
    }
    Ok(())
}

/// What the two isolation reads say about a live candidate (issue #16, r18
/// review, finding 3): the scope string AND the directory the role's own
/// writer keeps its records in must both be this installation's. A positive
/// mismatch from either is [`CandidateOwnership::NotOurs`]; any unreadable
/// piece with no mismatch is [`CandidateOwnership::Unknown`].
#[cfg(unix)]
pub(in crate::runtime) enum CandidateOwnership {
    Ours,
    NotOurs(String),
    Unknown(String),
}

#[cfg(unix)]
pub(in crate::runtime) fn candidate_ownership(
    own_scope: Option<&str>,
    candidate_scope: Option<String>,
    directory: Result<(), EvidenceError>,
) -> CandidateOwnership {
    let scope = match (own_scope, candidate_scope.as_deref()) {
        (Some(own), Some(now)) if own == now => Ok(()),
        (Some(_), Some(_)) => Err(EvidenceError::NotThisRole(
            "its instance dir is not ours".to_string(),
        )),
        _ => Err(EvidenceError::Unknown(
            "whether its instance dir is ours cannot be told".to_string(),
        )),
    };
    let mut unknown = None;
    for verdict in [scope, directory] {
        match verdict {
            Ok(()) => {}
            Err(EvidenceError::NotThisRole(why)) => return CandidateOwnership::NotOurs(why),
            Err(EvidenceError::Unknown(why)) => {
                unknown.get_or_insert(why);
            }
        }
    }
    match unknown {
        Some(why) => CandidateOwnership::Unknown(why),
        None => CandidateOwnership::Ours,
    }
}

/// Whether a candidate whose ownership cannot be confirmed may still be the
/// process the first look saw (issue #16, r18 review, finding 4; r19
/// review, finding 3): only a certain death or a READABLY DIFFERENT START
/// MARKER lets the sweep skip it. Anything that may still be the original
/// keeps the conservative stop.
/// A role that cannot be read does not hide the start marker: the instance
/// (`process_instance`) is an independent observation, and an unknown role
/// with a different instance is a successor, not a reason to stop. The old
/// arm asked only whether the NUMBER had a live process, which kept a
/// replaced candidate as "possibly the original" forever.
#[cfg(unix)]
pub(in crate::runtime) fn candidate_may_still_be_the_first_process(
    expected: &ProcessSnapshot,
    look: SnapshotLook,
) -> bool {
    match look {
        SnapshotLook::Running(now) => snapshots_are_one_process(expected, &now),
        SnapshotLook::Absent => false,
        SnapshotLook::Unknown(_) => {
            // A marker that can be read and differs is positive evidence of
            // a successor. A marker that cannot be read (or was never
            // read) leaves the question open; only a certain death closes
            // it.
            let replaced = matches!(
                (expected.instance, omtc_lib::uds_client::process_instance(expected.pid)),
                (Some(was), Some(now)) if was != now
            );
            !replaced && process_liveness(expected.pid) != ProcessLiveness::Dead
        }
    }
}

/// What an aborted sweep may say about the signals it already attempted.
/// The old wording counted attempts as ends (a refused `kill(2)` was
/// `ended += 1`) and then said "already ended", which delivery does not
/// prove either (issue #16, r17 review, finding 3; r18 review, finding 4).
#[cfg(unix)]
pub(in crate::runtime) fn sweep_progress_note(attempted: usize, delivered: usize) -> String {
    match (attempted, delivered) {
        (0, _) => "no orphan signal was attempted and nothing further was removed or started"
            .to_string(),
        (1, 0) => "1 orphan signal was attempted but not delivered, and nothing further was \
                   removed or started"
            .to_string(),
        (1, 1) => "1 orphan signal was attempted and delivered (its exit was not confirmed); \
                   nothing further was removed or started"
            .to_string(),
        (attempted, delivered) => format!(
            "{attempted} orphan signals were attempted and {delivered} delivered (whether they \
             exited was not confirmed); nothing further was removed or started"
        ),
    }
}

/// Whether the holder record is still absent before an orphan-holder
/// signal. ANY record that parses to a pid is an owner for this purpose: the
/// restart has already settled the one it ended and cleared the stale ones,
/// so whatever is here landed afterwards. The check does not probe that
/// pid's liveness or compare a start marker — a dead pid in the record
/// still stops the tail. `expecting` is
/// the candidate being re-checked
/// immediately before its signal; `None` is the pre-flight check that must
/// also run for an EMPTY first-round set.
pub(in crate::runtime) fn holder_registration_is_still_absent(expecting: Option<u32>) -> Result<(), String> {
    match read_pid_record(&holder::holder_pid_path()) {
        PidRecordRead::Missing => Ok(()),
        PidRecordRead::Pid(pid) if Some(pid) == expecting => Err(format!(
            "pty-holder (pid {pid}) has a registration while the restart waited; the record \
             shows a registration (a dead pid's included), not that this pid is alive, so \
             nothing further was removed or started"
        )),
        PidRecordRead::Pid(pid) => Err(format!(
            "a pty-holder (pid {pid}) registered while the restart waited; the first look's \
             orphan set is no longer valid, so nothing further was removed or started"
        )),
        PidRecordRead::Unparseable => Err(
            "the pty-holder record cannot be read (it names no process), so whether a holder \
             registered cannot be told; nothing further was removed or started"
                .to_string(),
        ),
        PidRecordRead::Unreadable(why) => Err(format!(
            "the pty-holder record cannot be read ({why}), so whether a holder registered \
             cannot be told; nothing further was removed or started"
        )),
    }
}

#[cfg(not(unix))]
pub(crate) fn orphan_holder_snapshots() -> Vec<ProcessSnapshot> {
    Vec::new()
}

/// No process can be enumerated here, so no CANDIDATE can be confirmed —
/// but the registration check does not need enumeration and must still
/// run: on Windows a holder that
/// registered between the restart's own holder step and the spawn was
/// otherwise invisible to the empty tail sweep.
#[cfg(not(unix))]
pub(crate) fn kill_confirmed_orphan_holders(
    _confirmed: &[ProcessSnapshot],
) -> Result<(), String> {
    holder_registration_is_still_absent(None)
}

#[cfg(windows)]
pub(crate) fn kill_orphan_holders() {
    // No reliable cross-process query on Windows without WMI.
    // The PID file check in ensure_holder_running() is sufficient.
}
