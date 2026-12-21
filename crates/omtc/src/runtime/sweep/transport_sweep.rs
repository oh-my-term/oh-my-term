use super::*;

/// The orphan transport-shaped processes of this instance that are alive at
/// the FIRST look of an explicit restart, snapshotted (issue #16, r16
/// review, finding 1). The old sweep re-ran the enumeration at the moment
/// of the kill, so a transport (or a launcher's worker) that registered
/// while the restart waited could be ended as debris the restart never saw.
/// The candidate rule is the same as [`orphan_holder_snapshots`]: this
/// instance's scope, no record naming it, and the TERMINATION role (the
/// liberal line keeps a record; it does not authorize a signal).
/// Candidates whose role cannot be judged are not included: an unconfirmed
/// orphan is left running rather than guessed at.
#[cfg(unix)]
pub(crate) fn orphan_transport_snapshots() -> Vec<ProcessSnapshot> {
    orphan_transport_snapshots_with(
        read_pid_file(&pid_file_path()),
        read_pid_file(&omt_common::paths::worker_pid_path()),
    )
}

#[cfg(unix)]
fn orphan_transport_snapshots_with(
    tracked_pid: Option<u32>,
    worker_pid: Option<u32>,
) -> Vec<ProcessSnapshot> {
    scoped_orphan_candidates(daemon_orphan_process_pattern(), tracked_pid, "transport")
        .into_iter()
        // The scope string alone cannot prove the records are OURS: a
        // shared OMT_DIR hides a different HOME, where the transport writes
        //.
        .filter(|pid| keeps_role_records_here(*pid, Role::Transport))
        // The recorded launcher worker runs the same `omtc-run start` line
        // as a transport. It is registered, not an orphan: the worker sweep
        // judges it with its own evidence. A worker that registers AFTER
        // this capture is caught by the current-record check before the
        // first signal.
        .filter(|pid| Some(*pid) != worker_pid)
        .filter_map(|pid| match snapshot_of_role(pid, transport_termination_reading) {
            SnapshotLook::Running(snapshot) => Some(snapshot),
            SnapshotLook::Absent => None,
            SnapshotLook::Unknown(why) => {
                tracing::info!(
                    "orphan transport (pid {pid}) is not ended: its role cannot be judged \
                     ({why})"
                );
                None
            }
        })
        .collect()
}

/// Sweep only transports confirmed before the restart waited. Recheck both current
/// registrations even for an empty set and before each signal. A new transport or
/// changed worker pid or instance blocks further cleanup and spawning.
#[cfg(unix)]
pub(crate) fn kill_confirmed_orphan_transports(
    confirmed: &[ProcessSnapshot],
    first_worker: &SlotWorkerObservation,
) -> Result<(), String> {
    kill_confirmed_orphan_transports_with(confirmed, first_worker, sigkill_attempt)
}

#[cfg(unix)]
pub(in crate::runtime) fn kill_confirmed_orphan_transports_with(
    confirmed: &[ProcessSnapshot],
    first_worker: &SlotWorkerObservation,
    signal: impl FnMut(u32) -> SignalAttempt,
) -> Result<(), String> {
    kill_confirmed_orphan_transports_scoped(
        confirmed,
        first_worker,
        signal,
        own_instance_scope,
        instance_scope_of,
    )
}

/// [`kill_confirmed_orphan_transports_with`] with the scope reads injected,
/// so "the scope changed" (skip) and "it cannot be read" (stop) can be
/// exercised deterministically.
/// Decision order: liveness; the INSTANCE (only the
/// process the first look saw); ownership (scope string AND the
/// transport's own record directory); then the signal. A scope that cannot
/// be read re-examines the original first: a certain death or replacement
/// is skipped, anything that may still be the original stops the sweep.
#[cfg(unix)]
pub(in crate::runtime) fn kill_confirmed_orphan_transports_scoped(
    confirmed: &[ProcessSnapshot],
    first_worker: &SlotWorkerObservation,
    signal: impl FnMut(u32) -> SignalAttempt,
    own_scope: impl FnOnce() -> Option<String>,
    scope_of: impl FnMut(u32) -> Option<String>,
) -> Result<(), String> {
    kill_confirmed_orphan_transports_deciding(
        confirmed,
        first_worker,
        signal,
        own_scope,
        scope_of,
        |pid| snapshot_of_role(pid, transport_termination_reading),
    )
}

/// [`kill_confirmed_orphan_transports_scoped`] with the ROLE reader
/// injected too, so an unreadable role can be exercised against the
/// production decision order.
#[cfg(unix)]
pub(in crate::runtime) fn kill_confirmed_orphan_transports_deciding(
    confirmed: &[ProcessSnapshot],
    first_worker: &SlotWorkerObservation,
    mut signal: impl FnMut(u32) -> SignalAttempt,
    own_scope: impl FnOnce() -> Option<String>,
    mut scope_of: impl FnMut(u32) -> Option<String>,
    mut role_of: impl FnMut(u32) -> SnapshotLook,
) -> Result<(), String> {
    transport_registrations_are_still_absent(first_worker, None)?;
    let own_scope = own_scope();
    let mut attempted = 0usize;
    let mut delivered = 0usize;
    for expected in confirmed {
        if let Err(reason) =
            transport_registrations_are_still_absent(first_worker, Some(expected.pid))
        {
            return Err(format!(
                "{reason}; {}",
                sweep_progress_note(attempted, delivered)
            ));
        }
        // A candidate that is certainly gone is no obstacle (issue #16,
        // r17 review, finding 3 has the same rule for holders): the restart
        // waited, and an orphan that ended on its own is not an owner.
        if process_liveness(expected.pid) == ProcessLiveness::Dead {
            tracing::info!(
                "not ending orphan transport (pid {}): it exited while the restart waited",
                expected.pid
            );
            continue;
        }
        // The START MARKER and the ROLE are separate observations (issue
        // #16, r19 review, finding 3): only a certain death, a readably
        // different instance, or a positively different role lets the sweep
        // skip. A role that cannot be read does not by itself mean the
        // original is gone.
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
                        "not ending orphan transport (pid {}): the number now names another \
                         instance (pid {})",
                        expected.pid,
                        now.pid
                    );
                    continue;
                }
                SnapshotLook::Absent => {
                    tracing::info!(
                        "not ending orphan transport (pid {}): it exited while the restart \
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
                            "not ending orphan transport (pid {}): it is no longer the first \
                             look's process",
                            expected.pid
                        );
                        continue;
                    }
                    Some(why)
                }
            }
        };
        // Ownership: the scope string (OMT_DIR first) AND the directory the
        // transport itself writes its records in (its rule is HOME). The
        // role and instance reads know neither (issue #16, r17 review,
        // finding 2; r18 review, finding 3). It is read even when the role
        // is Unknown: another installation's process is skipped, and only
        // one that may still be this installation's is refused.
        match candidate_ownership(
            own_scope.as_deref(),
            scope_of(expected.pid),
            record_directory_is_ours(expected.pid, Role::Transport),
        ) {
            CandidateOwnership::Ours => {
                if let Some(why) = role_unknown {
                    return Err(format!(
                        "transport (pid {}) may still be the first look's process, but its \
                         role cannot be re-verified ({why}); {}. Run `omtc status` and decide \
                         from there",
                        expected.pid,
                        sweep_progress_note(attempted, delivered)
                    ));
                }
            }
            CandidateOwnership::NotOurs(why) => {
                tracing::info!(
                    "not ending orphan transport (pid {}): {why}",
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
                        "not ending orphan transport (pid {}): it is no longer the first \
                         look's process",
                        expected.pid
                    );
                    continue;
                }
                return Err(format!(
                    "whether transport (pid {}) still belongs to this installation cannot be \
                     told ({why}); {}. Run `omtc status` and decide from there",
                    expected.pid,
                    sweep_progress_note(attempted, delivered)
                ));
            }
        }
        tracing::warn!("killing orphan transport (pid {})", expected.pid);
        attempted += 1;
        match signal(expected.pid) {
            SignalAttempt::Sent => delivered += 1,
            SignalAttempt::Gone => tracing::info!(
                "orphan transport (pid {}) was already gone when its signal was attempted",
                expected.pid
            ),
            SignalAttempt::Failed(error) => tracing::warn!(
                "could not signal orphan transport (pid {}): {error}",
                expected.pid
            ),
        }
    }
    Ok(())

}

/// Only the original worker registration may remain, even if that first observation
/// classified it as absent. A new transport or a changed worker pid or instance stops
/// the sweep.
pub(in crate::runtime) fn transport_registrations_are_still_absent(
    first_worker: &SlotWorkerObservation,
    expecting: Option<u32>,
) -> Result<(), String> {
    // After its own step the transport record is absent: it was settled
    // while it still named the ended process, or re-judged absent. A record
    // here is a successor, and anything unreadable is ownership that cannot
    // be told.
    match read_pid_record(&pid_file_path()) {
        PidRecordRead::Missing => {}
        PidRecordRead::Pid(pid) => {
            return Err(format!(
                "a transport (pid {pid}) registered while the restart waited; it is not an \
                 orphan and nothing further was removed or started"
            ))
        }
        PidRecordRead::Unparseable => {
            return Err(
                "the transport record cannot be read (it names no process), so whether a \
                 transport registered cannot be told; nothing further was removed or started"
                    .to_string(),
            )
        }
        PidRecordRead::Unreadable(why) => {
            return Err(format!(
                "the transport record cannot be read ({why}), so whether a transport \
                 registered cannot be told; nothing further was removed or started"
            ))
        }
    }
    // The worker record may still name the registration the restart's
    // first look observed; that one is unchanged by definition. A candidate
    // that IS that process is a registered owner now, not an orphan, and
    // any OTHER registration — another pid, or another instance behind the
    // same number — is new.
    match read_pid_record(&omt_common::paths::worker_pid_path()) {
        PidRecordRead::Missing => Ok(()),
        PidRecordRead::Pid(pid) if first_worker.recorded_pid == Some(pid) => {
            if !first_worker.still_the_same_registration(pid) {
                return Err(format!(
                    "the launcher's worker record still names pid {pid}, but that number does \
                     not name the process the first look observed; a worker (or another \
                     process) registered while the restart waited, so nothing further was \
                     removed or started"
                ));
            }
            if Some(pid) == expecting {
                return Err(format!(
                    "pid {pid} registered as the launcher's worker while the restart \
                     waited; it is an owner now, not an orphan, so nothing further was \
                     removed or started"
                ));
            }
            Ok(())
        }
        PidRecordRead::Pid(pid) => Err(format!(
            "the launcher's worker (pid {pid}) registered while the restart waited; it is \
             not an orphan and nothing further was removed or started"
        )),
        PidRecordRead::Unparseable => Err(
            "the launcher's worker record cannot be read (it names no process), so whether a \
             worker registered cannot be told; nothing further was removed or started"
                .to_string(),
        ),
        PidRecordRead::Unreadable(why) => Err(format!(
            "the launcher's worker record cannot be read ({why}), so whether a worker \
             registered cannot be told; nothing further was removed or started"
        )),
    }
}

/// The `omtc stop` sweep (issue #12): capture the candidates now, end only
/// those, and re-verify each one's instance and the current registrations
/// before its signal — the same rule the restart uses. `stop` is
/// destructive by design, so a registration that appeared between its own
/// first look and the signal only stops this sweep (the next `stop` sees
/// the new state); it is reported, never guessed around.
#[cfg(unix)]
pub(crate) fn kill_orphan_daemons(tracked_pid: Option<u32>) {
    // `stop` has no earlier worker look to bind to: the record as it is
    // read here IS the registration this sweep starts from. Its pid and
    // instance are kept, so a successor that reuses the number is still
    // told apart.
    let first_worker = SlotWorkerObservation::from_record(read_pid_record(
        &omt_common::paths::worker_pid_path(),
    ));
    let confirmed = orphan_transport_snapshots_with(tracked_pid, first_worker.recorded_pid);
    if let Err(reason) =
        kill_confirmed_orphan_transports_with(&confirmed, &first_worker, sigkill_attempt)
    {
        tracing::warn!("orphan transport sweep stopped: {reason}");
    }
}

/// A slot worker can also be the transport. The orphan sweep deliberately leaves it
/// for separate authorization, so stop must report a surviving worker without
/// signalling it. Classify dispatch first, then check scope and the transport's
/// HOME-based record directory before opening either record. A stable management
/// command, dead process or other installation is excluded. A confirmed transport is
/// reported by instance even if its arguments prohibit termination. Unknown ownership
/// or readiness leaves stop unfinished.
#[cfg(target_os = "linux")]
pub(crate) fn worker_recorded_transport() -> Result<Option<ProcessSnapshot>, String> {
    worker_recorded_transport_observed(&omtc_lib::uds_client::process_instance)
}

/// [`worker_recorded_transport`] with the process-instance reader supplied.
/// Production calls this with the platform reader; the regression test
/// drives the entry snapshot and the tick read after the records through
/// it, so the instance contract is checked in the branch the report really
/// takes.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn worker_recorded_transport_observed(
    instance_of: &impl Fn(u32) -> Option<u64>,
) -> Result<Option<ProcessSnapshot>, String> {
    let pid = match read_pid_record(&omt_common::paths::worker_pid_path()) {
        PidRecordRead::Missing => return Ok(None),
        PidRecordRead::Pid(pid) => pid,
        PidRecordRead::Unparseable => {
            return Err(
                "worker.pid is there but names no process, so whether a transport is still \
                 running cannot be told"
                    .to_string(),
            )
        }
        PidRecordRead::Unreadable(why) => {
            return Err(format!(
                "worker.pid cannot be read ({why}), so whether a transport is still running \
                 cannot be told"
            ))
        }
    };
    match process_liveness(pid) {
        ProcessLiveness::Dead => return Ok(None),
        ProcessLiveness::Unknown => {
            return Err(format!(
                "worker.pid names pid {pid}, and whether it is alive cannot be told"
            ))
        }
        ProcessLiveness::Alive => {}
    }
    // The ENTRY is read first (dispatch and program identity only): a
    // stable management command is positively NOT a transport and returns
    // before ownership, and nothing here opens a record file (issue #16,
    // r20 review, finding 3; r24 review, finding 2).
    let entry =
        snapshot_of_role_with(pid, transport_report_entry_reading, |candidate| {
            instance_of(candidate)
        });
    if matches!(entry, SnapshotLook::Absent) {
        // Positively not a transport of this installation's role: nothing
        // is left running here.
        return Ok(None);
    }
    // OWNERSHIP BEFORE THE RECORDS:
    // both the coarse scope AND the transport's own record directory must
    // be this installation's. A candidate already excluded here is skipped
    // without opening its `terminal.pid`/`terminal.ready` at all — an
    // external record that blocks (a FIFO) must not keep the command from
    // the conclusion its own scope has already given.
    let ownership = candidate_ownership(
        own_instance_scope().as_deref(),
        instance_scope_of(pid),
        record_directory_is_ours(pid, Role::Transport),
    );
    if let CandidateOwnership::NotOurs(why) = ownership {
        tracing::info!(
            "worker.pid names pid {pid}, which belongs to another installation: {why}"
        );
        return Ok(None);
    }
    match (entry, ownership) {
        (SnapshotLook::Running(snapshot), CandidateOwnership::Ours) => {
            // Only now are the process's own records opened and read. The
            // entry snapshot's instance must be the readiness record's and
            // the pid's after the records were read — otherwise a process
            // that took the number in between could vouch for the other
            // one's snapshot.
            match transport_record_names_this_process(pid, snapshot.instance, instance_of) {
                Ok(instance) => Ok(Some(ProcessSnapshot {
                    pid,
                    instance: Some(instance),
                })),
                Err(why) => Err(format!(
                    "worker.pid names pid {pid}, and whether it is still running a transport \
                     cannot be told ({why})"
                )),
            }
        }
        (SnapshotLook::Running(_), CandidateOwnership::NotOurs(_)) => {
            // Handled above; kept explicit so a later reordering cannot
            // silently turn another installation's transport into ours.
            Ok(None)
        }
        (SnapshotLook::Running(_), CandidateOwnership::Unknown(why)) => Err(format!(
            "worker.pid names pid {pid}, a process that entered the transport entry, but \
             whether it belongs to this installation and whether it has reached the transport \
             role cannot be told ({why})"
        )),
        (SnapshotLook::Unknown(_), CandidateOwnership::NotOurs(_)) => Ok(None),
        (SnapshotLook::Unknown(why), CandidateOwnership::Ours) => Err(format!(
            "worker.pid names pid {pid}, and whether it is still running a transport cannot be \
             told ({why})"
        )),
        (SnapshotLook::Unknown(role_why), CandidateOwnership::Unknown(own_why)) => Err(format!(
            "worker.pid names pid {pid}, and neither whether it is still running a transport \
             ({role_why}) nor whether it belongs to this installation ({own_why}) can be told"
        )),
        (SnapshotLook::Absent, _) => Ok(None),
    }
}

/// Linux 的未登记进程扫描才需要额外的 worker 报告。
#[cfg(not(target_os = "linux"))]
pub(crate) fn worker_recorded_transport() -> Result<Option<ProcessSnapshot>, String> {
    Ok(None)
}

/// No process listing here (the same reason as `kill_orphan_daemons`): the
/// restart's transport sweep has no candidates to confirm, and nothing can
/// be ended from this set.
#[cfg(not(unix))]
pub(crate) fn orphan_transport_snapshots() -> Vec<ProcessSnapshot> {
    Vec::new()
}

/// The same rule for the transport stage: no candidate can be enumerated on Windows, but the CURRENT
/// `terminal.pid`/`worker.pid` records CAN be read, and a transport that
/// registered after the tracked step must stop the restart just as it does
/// on Unix. The first-look worker registration is tolerated only unchanged;
/// the Windows handoff judgment lives in `slot_worker_observation`.
#[cfg(not(unix))]
pub(crate) fn kill_confirmed_orphan_transports(
    _confirmed: &[ProcessSnapshot],
    first_worker: &SlotWorkerObservation,
) -> Result<(), String> {
    transport_registrations_are_still_absent(first_worker, None)
}

#[cfg(windows)]
pub(crate) fn kill_orphan_daemons(_tracked_pid: Option<u32>) {
    // No reliable cross-process query on Windows without WMI.
}
