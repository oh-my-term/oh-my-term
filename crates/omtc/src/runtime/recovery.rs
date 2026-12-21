use super::*;

/// A new start resembles a survivor until it claims the slot. Registering it
/// prematurely makes both starters exit. The grace period is a heuristic. A stalled
/// starter, recent exec or slow takeover supervisor can outlive it. A younger survivor
/// can remain undetected until the next scan or takeover.
pub(in crate::runtime) const TRANSPORT_REGISTRATION_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// [`TRANSPORT_REGISTRATION_GRACE`], with a test-only override so a young
/// stand-in can play a survivor that is past the production grace (the
/// status re-registration test needs exactly that; production ignores it).
fn transport_registration_grace() -> std::time::Duration {
    #[cfg(test)]
    {
        if let Some(ms) = std::env::var("OMT_TEST_REGISTRATION_GRACE_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            return std::time::Duration::from_millis(ms);
        }
    }
    TRANSPORT_REGISTRATION_GRACE
}

/// Issue #12: live transport processes in THIS instance scope that the pid
/// file does not track, and that have been running long enough to be real
/// transports rather than `omtc start` invocations still in their claim
/// phase. Read-only sibling of the sweep above — `status` and `start` use
/// it to recognize a transport whose pid file was lost (a takeover race
/// deleted it while the survivor kept running) instead of misreporting
/// "not running" or stacking a second transport. The grace is spelled out
/// because the callers differ: production's registration grace, and
/// [`assess_transport_state_with_grace`]'s test seam.
#[cfg(unix)]
pub(in crate::runtime) fn find_untracked_transports_with_grace(min_age: std::time::Duration) -> Vec<u32> {
    scoped_orphan_candidates(
        daemon_orphan_process_pattern(),
        read_pid_file(&pid_file_path()),
        "transport",
    )
    .into_iter()
    .filter(|pid| {
        // Identity BEFORE counting (round-2 review): pgrep -f matches the
        // full cmdline STRING, and the `( |$)` tail admits trailing args —
        // a process merely CARRYING "omtc start" in its arguments would
        // match and could flip a single survivor into a destructive Sweep.
        // The argv shape check is the real identity gate — the liberal one
        // (a scan decides whether a record is KEPT, never whether to kill).
        if !is_transport_candidate(*pid) {
            tracing::info!(
                "skipping transport (pid {pid}): cmdline matched the pattern but argv is not a transport"
            );
            return false;
        }
        let ok = process_older_than(*pid, min_age);
        if !ok {
            tracing::info!(
                "skipping transport (pid {pid}): started less than {:?} ago — \
                 likely a `start` invocation still in its claim phase, not a survivor",
                min_age
            );
        }
        ok
    })
    .collect()
}

#[cfg(target_os = "linux")]
pub(in crate::runtime) fn process_older_than(pid: u32, min_age: std::time::Duration) -> bool {
    let Some(start_ticks) = process_start_ticks(pid) else {
        return false;
    };
    // Container runtimes can virtualize /proc/uptime independently of /proc/PID/stat.
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
        return false;
    }
    let uptime_secs = now.tv_sec as f64 + now.tv_nsec as f64 / 1e9;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return false;
    }
    let age_secs = uptime_secs - start_ticks as f64 / hz as f64;
    age_secs >= min_age.as_secs_f64()
}

/// No /proc stat on other platforms — but the instance-scope check below
/// already yields no candidates there, so this only keeps the filter
/// compiles-clean.
#[cfg(all(unix, not(target_os = "linux")))]
pub(in crate::runtime) fn process_older_than(_pid: u32, _min_age: std::time::Duration) -> bool {
    true
}

/// No reliable cross-process query on Windows (same fail-safe as the kill
/// sweeps): the heal decision degrades to whatever the pid file says.
#[cfg(windows)]
pub(crate) fn find_untracked_transports() -> Vec<u32> {
    Vec::new()
}

/// Issue #12 pid-file self-healing decision (pure kernel, testable).
/// The pid file can be lost under a LIVE transport — the takeover race from
/// the field report: the new transport exits and deletes the pid file it
/// wrote, the surviving old transport runs on with no tracking, `status`
/// misreports "Transport not running", and `start` stacks a second
/// transport next to the survivor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TransportHeal {
    /// The pid file names a live transport — nothing to heal.
    Tracked(u32),
    /// Exactly one untracked transport survived: re-register the pid file
    /// under it and treat it as the running transport.
    Reregister(u32),
    /// Takeover-race debris: several transports alive, none tracked. Sweep
    /// them and let the caller start one clean instance.
    Sweep(Vec<u32>),
    /// A record names a live process whose role cannot be verified (or
    /// says nothing readable): it may be the transport. Nothing is
    /// deleted, swept or started; the caller reports it.
    Unverifiable { pid: Option<u32>, why: String },
    /// No transport is running at all.
    NoneRunning,
}

pub(in crate::runtime) fn transport_heal_decision(tracked: Option<u32>, untracked: &[u32]) -> TransportHeal {
    match tracked {
        Some(pid) => TransportHeal::Tracked(pid),
        None => match untracked {
            [] => TransportHeal::NoneRunning,
            [only] => TransportHeal::Reregister(*only),
            many => TransportHeal::Sweep(many.to_vec()),
        },
    }
}

/// Resolve the transport's real state around a possibly-lost pid file.
pub(crate) fn assess_transport_state() -> TransportHeal {
    assess_transport_state_with_grace(transport_registration_grace())
}

/// [`assess_transport_state`] with the scan's registration grace spelled
/// out (tests drive a young survivor; production's grace keeps a starting
/// `omtc start` from being read as one).
pub(crate) fn assess_transport_state_with_grace(
    min_age: std::time::Duration,
) -> TransportHeal {
    let path = pid_file_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(pid) => match transport_record_standing(
                pid,
                process_liveness(pid),
                transport_role_reading(pid),
            ) {
                TransportRecordStanding::Running => return TransportHeal::Tracked(pid),
                TransportRecordStanding::Unknown(why) => {
                    return TransportHeal::Unverifiable { pid: Some(pid), why }
                }
                TransportRecordStanding::Stale => {}
            },
            Err(_) => {
                return TransportHeal::Unverifiable {
                    pid: None,
                    why: "the pid record is there but names no process".to_string(),
                }
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return TransportHeal::Unverifiable {
                pid: None,
                why: format!("the pid record cannot be read ({error})"),
            }
        }
    }
    #[cfg(unix)]
    let untracked = find_untracked_transports_with_grace(min_age);
    #[cfg(not(unix))]
    let untracked = {
        let _ = min_age;
        find_untracked_transports()
    };
    transport_heal_decision(None, &untracked)
}

/// Outcome of re-registering a lost pid file under a scanned survivor.
/// Callers must distinguish these: `OwnerAppeared` means a live transport
/// owns the file (treat it as running), `WriteFailed` must be reported, not
/// silently treated as "nothing found".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReregisterOutcome {
    /// File created (O_EXCL) naming the survivor.
    Registered,
    /// The file gained a live transport owner since the scan (a concurrent
    /// takeover or `start` claim) — `pid` is that owner; the file is theirs.
    OwnerAppeared(u32),
    /// The survivor died (or is no longer transport-shaped / past the
    /// registration grace) between the scan and the registration attempt.
    CandidateGone,
    /// The registration write itself failed — carried verbatim.
    WriteFailed(String),
}

/// Recheck liveness, arguments and grace before registering a survivor. Reclaim only
/// verified stale registrations and use O_EXCL to let a concurrent takeover win. A
/// plain takeover write can still race between create and write. Later status or start
/// scans retry recovery.
pub(crate) fn reregister_lost_pid_file(pid: u32) -> ReregisterOutcome {
    reregister_lost_pid_file_with_grace(
        pid,
        #[cfg(unix)]
        transport_registration_grace(),
    )
}

/// Test seam for the grace (tests drive the write paths with young
/// transport-shaped children instead of waiting out 30s).
pub(in crate::runtime) fn reregister_lost_pid_file_with_grace(
    pid: u32,
    #[cfg(unix)] min_age: std::time::Duration,
) -> ReregisterOutcome {
    reregister_lost_pid_file_with(
        pid,
        #[cfg(unix)]
        min_age,
        transport_role_reading,
    )
}

/// [`reregister_lost_pid_file_with_grace`] with the role reader for the
/// process the pid file ALREADY names supplied by the caller — the
/// production reader is [`transport_role_reading`], and a test can state
/// that the identity cannot be read (issue #16, codex round 11, finding 5:
/// the current-record check collapsed "unreadable" into "not a transport"
/// and deleted the record).
pub(in crate::runtime) fn reregister_lost_pid_file_with(
    pid: u32,
    #[cfg(unix)] min_age: std::time::Duration,
    current_role_reading: impl Fn(u32) -> RoleReading,
) -> ReregisterOutcome {
    if let Some(owner) = is_daemon_running() {
        return ReregisterOutcome::OwnerAppeared(owner);
    }
    #[cfg(unix)]
    if !(is_process_running(pid) && is_transport_candidate(pid) && process_older_than(pid, min_age)) {
        return ReregisterOutcome::CandidateGone;
    }
    #[cfg(not(unix))]
    if !(is_process_running(pid) && is_transport_candidate(pid)) {
        return ReregisterOutcome::CandidateGone;
    }
    let path = pid_file_path();
    // What is on disk RIGHT NOW (a live transport may have registered
    // between the is_daemon_running check above and here — re-verify
    // before replacing anything): a live owner → theirs; a dead-pid file →
    // stale, replace; an UNPARSEABLE file → a crashed create-then-write
    // residue that would wedge both this heal and try_claim's reclaim
    // forever (every later create_new fails AlreadyExists) — remove it,
    // but only once it is demonstrably old, so a concurrent claimer's
    // sub-millisecond create→write window is not raced.
    match read_pid_record(&path) {
        PidRecordRead::Pid(current) => {
            // The same three-way judgment the claim path makes (issue #16,
            // codex round 11, finding 5): a live process whose role cannot
            // be read is NOT a stale record. Removing it would hand its
            // record to the registration below (and its role to nobody).
            match transport_record_standing(
                current,
                process_liveness(current),
                current_role_reading(current),
            ) {
                TransportRecordStanding::Running => {
                    return ReregisterOutcome::OwnerAppeared(current)
                }
                TransportRecordStanding::Unknown(why) => {
                    return ReregisterOutcome::WriteFailed(format!(
                        "the pid file names pid {current}, and whether it is a transport \
                         cannot be told ({why}); it was left alone"
                    ))
                }
                TransportRecordStanding::Stale => {}
            }
            // The record was judged stale from a read, but a writer may
            // have replaced it since: claim it and re-read the claim, or a
            // concurrent registration is unlinked by path (issue #16,
            // codex round 13, finding 5).
            match remove_record_if_it_names(&path, current) {
                RecordRemoval::Removed | RecordRemoval::AlreadyGone => {}
                RecordRemoval::NotNamed | RecordRemoval::ChangedHands(_) => {
                    return appeared_record_outcome(read_pid_record(&path), |owner| {
                        transport_record_standing(
                            owner,
                            process_liveness(owner),
                            current_role_reading(owner),
                        )
                    });
                }
                RecordRemoval::Unreadable(why) => {
                    return ReregisterOutcome::WriteFailed(format!(
                        "{why}; it was left alone, and no pid file was registered"
                    ))
                }
                RecordRemoval::ClaimFailed(error) => {
                    return ReregisterOutcome::WriteFailed(format!(
                        "the stale pid file could not be claimed for removal ({error}); it \
                         was left alone"
                    ))
                }
                RecordRemoval::StillBeingWritten(why) => {
                    return ReregisterOutcome::WriteFailed(why)
                }
            }
        }
        // A file that could not be READ is not a residue: it may be a
        // valid registration this process is not allowed to read, and
        // deleting it by path would be acting on a record never seen
        //.
        PidRecordRead::Unreadable(why) => {
            return ReregisterOutcome::WriteFailed(format!(
                "{why}; it was left alone, and no pid file was registered"
            ))
        }
        PidRecordRead::Unparseable => {
            const UNPARSEABLE_RESIDUE_AFTER: std::time::Duration =
                std::time::Duration::from_secs(5);
            // The age and the file's identity are read together, and both
            // are re-proved on the claimed copy: a writer that replaces the
            // name between these two observations must not lose its fresh,
            // half-written registration to a removal that judged the OLD
            // file.
            let before = match RecordFileSnapshot::of(&path) {
                Ok(before) => before,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return ReregisterOutcome::WriteFailed(
                        "the pid file vanished while it was being judged; no pid file was \
                         registered"
                            .to_string(),
                    )
                }
                Err(error) => {
                    return ReregisterOutcome::WriteFailed(format!(
                        "the pid file {} could not be inspected ({error}); it was left alone, \
                         and no pid file was registered",
                        path.display()
                    ))
                }
            };
            if !before.is_old_enough(UNPARSEABLE_RESIDUE_AFTER) {
                // Fresh and unparseable — most likely a concurrent claimer
                // mid-write. Treat the slot as occupied and back off.
                return ReregisterOutcome::WriteFailed(
                    "pid file exists but does not parse (created moments ago — likely mid-write)"
                        .to_string(),
                );
            }
            // Claim the old residue and read it again: a registration that
            // landed while it was being claimed is put back, never removed
            // by path (issue #16, codex round 13, finding 5; identity and
            // age in round 14).
            match remove_unparseable_residue(&path, &before, UNPARSEABLE_RESIDUE_AFTER) {
                RecordRemoval::Removed | RecordRemoval::AlreadyGone => {}
                RecordRemoval::NotNamed | RecordRemoval::ChangedHands(_) => {
                    return appeared_record_outcome(read_pid_record(&path), |owner| {
                        transport_record_standing(
                            owner,
                            process_liveness(owner),
                            current_role_reading(owner),
                        )
                    })
                }
                RecordRemoval::Unreadable(why) => {
                    return ReregisterOutcome::WriteFailed(format!(
                        "{why}; it was left alone, and no pid file was registered"
                    ))
                }
                RecordRemoval::ClaimFailed(error) => {
                    return ReregisterOutcome::WriteFailed(format!(
                        "the unparseable pid file could not be claimed for removal ({error}); \
                         it was left alone"
                    ))
                }
                RecordRemoval::StillBeingWritten(why) => {
                    return ReregisterOutcome::WriteFailed(why)
                }
            }
        }
        PidRecordRead::Missing => {}
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => match std::io::Write::write_all(&mut file, pid.to_string().as_bytes()) {
            Ok(()) => ReregisterOutcome::Registered,
            Err(e) => {
                // Never leave the just-created file behind empty: it would
                // never parse and would wedge every later create_new. (If a
                // takeover interleaved a full write into our inode in this
                // window, removing it costs one bounded re-heal cycle — see
                // the doc above; keeping it wedges permanently.)
                let _ = std::fs::remove_file(&path);
                ReregisterOutcome::WriteFailed(e.to_string())
            }
        },
        // Someone registered between our checks and the create — they win;
        // report them so the caller treats the file as owned, not lost.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => appeared_record_outcome(
            read_pid_record(&path),
            |owner| {
                transport_record_standing(
                    owner,
                    process_liveness(owner),
                    current_role_reading(owner),
                )
            },
        ),
        Err(e) => ReregisterOutcome::WriteFailed(e.to_string()),
    }
}

/// What a record that APPEARED between the re-registration's check and its
/// `create_new` means: the old
/// branch returned `OwnerAppeared` for any parseable number, and the
/// caller then treated a dead or non-transport pid as the owner of a live
/// transport. Only a live transport is an owner; what cannot be judged,
/// and what is not one, stop the registration with the reason.
pub(in crate::runtime) fn appeared_record_outcome(
    record: PidRecordRead,
    standing: impl FnOnce(u32) -> TransportRecordStanding,
) -> ReregisterOutcome {
    match record {
        PidRecordRead::Pid(owner) => match standing(owner) {
            TransportRecordStanding::Running => ReregisterOutcome::OwnerAppeared(owner),
            TransportRecordStanding::Unknown(why) => ReregisterOutcome::WriteFailed(format!(
                "a pid file naming pid {owner} appeared, and whether it is a transport cannot be told ({why}); it was left alone"
            )),
            TransportRecordStanding::Stale => ReregisterOutcome::WriteFailed(format!(
                "a pid file naming pid {owner} appeared, but that is not a live transport — the record was left in place for the next look"
            )),
        },
        PidRecordRead::Unparseable => ReregisterOutcome::WriteFailed(
            "pid file appeared but does not parse (concurrent create_new race)".to_string(),
        ),
        PidRecordRead::Unreadable(why) => ReregisterOutcome::WriteFailed(format!(
            "{why}; the record that appeared was left alone"
        )),
        PidRecordRead::Missing => ReregisterOutcome::WriteFailed(
            "pid file appeared and vanished again before it could be read".to_string(),
        ),
    }
}
