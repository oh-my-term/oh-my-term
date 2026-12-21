use super::*;

/// What one look at a role's record and process established (issue #16,
/// codex round 10, finding 5): ABSENT (no record, a dead process, or
/// positive evidence of another role), the snapshot, or UNKNOWN — a record
/// that cannot be read or parsed, a process whose liveness cannot be told,
/// or a role whose command line / instance cannot be read. The last one is
/// not "absent": a caller that would delete a record or start a second
/// process on "absent" must stop and report instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SnapshotLook {
    Absent,
    Running(ProcessSnapshot),
    Unknown(String),
}

impl SnapshotLook {
    /// The snapshot, when the role is verifiably there.
    pub(crate) fn snapshot(&self) -> Option<ProcessSnapshot> {
        match self {
            SnapshotLook::Running(snapshot) => Some(*snapshot),
            SnapshotLook::Absent | SnapshotLook::Unknown(_) => None,
        }
    }

    /// Why nothing could be told, when that is the answer.
    pub(crate) fn unknown_reason(&self) -> Option<&str> {
        match self {
            SnapshotLook::Unknown(reason) => Some(reason),
            SnapshotLook::Absent | SnapshotLook::Running(_) => None,
        }
    }
}

/// One record file's pid: `Ok(None)` — no record; `Err` — a record that is
/// there but cannot be read as a pid (never read as absent).
fn record_pid_reading(path: &std::path::Path) -> Result<Option<u32>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| format!("the record {} does not name a process", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "the record {} cannot be read ({error})",
            path.display()
        )),
    }
}

/// Read the process instance before and after the role check. Both positive and
/// negative verdicts require one stable instance. A reused pid could otherwise pin the
/// successor or let a restart proceed on a false absence. Return Unknown when this
/// platform supports instance reads but the evidence is incomplete.
pub(in crate::runtime) fn snapshot_of_role_with(
    pid: u32,
    read_role: impl FnOnce(u32) -> RoleReading,
    instance_of: impl FnMut(u32) -> Option<u64>,
) -> SnapshotLook {
    snapshot_of_role_observed(pid, read_role, instance_of).0
}

/// [`snapshot_of_role_with`] that also returns the INSTANCE the role was
/// judged of. An `Absent` verdict used to
/// throw that instance away, and the caller read `process_instance` again
/// afterwards — so the negative answer about one process instance could be
/// stored next to whatever the number named a moment later. The instance
/// here is exactly the one bracketed around the role read; `None` when the
/// two reads disagreed, when the role could not be read at all, or when the
/// platform has no instance reader.
fn snapshot_of_role_observed(
    pid: u32,
    read_role: impl FnOnce(u32) -> RoleReading,
    mut instance_of: impl FnMut(u32) -> Option<u64>,
) -> (SnapshotLook, Option<u64>) {
    let before = instance_of(pid);
    let reading = read_role(pid);
    if let RoleReading::Unknown(reason) = reading {
        return (SnapshotLook::Unknown(reason), None);
    }
    let after = instance_of(pid);
    let instance = instance_bracketed(before, after);
    if process_instances_are_known() && instance.is_none() {
        return (
            SnapshotLook::Unknown(format!(
                "pid {pid} could not be tied to one process instance while its role was read \
                 ({before:?} then {after:?}), so it cannot be told apart from a recycled number"
            )),
            None,
        );
    }
    match reading {
        RoleReading::IsRole => (
            SnapshotLook::Running(ProcessSnapshot { pid, instance }),
            instance,
        ),
        RoleReading::NotRole => (SnapshotLook::Absent, instance),
        // Handled above: the role is not judged of a process nobody read.
        RoleReading::Unknown(reason) => (SnapshotLook::Unknown(reason), None),
    }
}

/// [`snapshot_of_role_with`] on this platform's instance reader.
pub(in crate::runtime) fn snapshot_of_role(pid: u32, reading: impl FnOnce(u32) -> RoleReading) -> SnapshotLook {
    snapshot_of_role_with(pid, reading, omtc_lib::uds_client::process_instance)
}

/// [`snapshot_of_role`] for a record at `path` whose role is read by
/// `reading`: absent, running, or unknown — never absent because the
/// evidence was unreadable.
pub(in crate::runtime) fn look_at_role_record(
    path: &std::path::Path,
    reading: impl FnOnce(u32) -> RoleReading,
) -> SnapshotLook {
    let pid = match record_pid_reading(path) {
        Ok(Some(pid)) => pid,
        Ok(None) => return SnapshotLook::Absent,
        Err(reason) => return SnapshotLook::Unknown(reason),
    };
    match process_liveness(pid) {
        ProcessLiveness::Dead => SnapshotLook::Absent,
        ProcessLiveness::Unknown => SnapshotLook::Unknown(format!(
            "the record names pid {pid}, and whether it is alive could not be told"
        )),
        ProcessLiveness::Alive => snapshot_of_role(pid, reading),
    }
}

/// The transport's record and role, looked at once ([`SnapshotLook`]).
pub(crate) fn daemon_look() -> SnapshotLook {
    look_at_role_record(&pid_file_path(), transport_role_reading)
}

/// What a live process's command line says when the question is whether it
/// may be ENDED, not whether its record must be kept. A process that passes only the LIBERAL reading is
/// still a transport — it runs under arguments the dispatcher accepts — but
/// not one this build ends by; that is `Unknown`, so every termination
/// entry keeps the record and stops instead of signalling it.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn transport_termination_reading(pid: u32) -> RoleReading {
    match transport_role_reading(pid) {
        RoleReading::NotRole => RoleReading::NotRole,
        RoleReading::Unknown(why) => RoleReading::Unknown(why),
        RoleReading::IsRole => match transport_role_reading_exact(pid) {
            RoleReading::IsRole => RoleReading::IsRole,
            RoleReading::NotRole => RoleReading::Unknown(format!(
                "pid {pid} runs a transport under arguments this omtc runs but does not end \
                 by; it was left running and its record kept"
            )),
            RoleReading::Unknown(why) => RoleReading::Unknown(format!(
                "pid {pid} may be a transport, and whether its command line is one this omtc \
                 may end by cannot be read ({why})"
            )),
        },
    }
}

/// Other non-Linux/non-Windows/non-macOS Unix: fail closed for termination.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(in crate::runtime) fn transport_termination_reading(pid: u32) -> RoleReading {
    RoleReading::Unknown(format!(
        "this platform cannot verify the command line of pid {pid}"
    ))
}

/// The transport's record and its TERMINATION role, looked at once. `stop`
/// and the explicit `restart` use this before any signal: the liberal
/// reading keeps a record, the exact one alone authorizes an end.
pub(crate) fn daemon_termination_look() -> SnapshotLook {
    look_at_role_record(&pid_file_path(), transport_termination_reading)
}

/// Whether two snapshots name the SAME process — the pid, and whichever
/// instance evidence the platform can read. A platform that cannot read
/// instances has only the number (its trusted-record policy); one that can
/// and did not read either side has no identity to compare.
pub(in crate::runtime) fn snapshots_are_one_process(one: &ProcessSnapshot, other: &ProcessSnapshot) -> bool {
    one.pid == other.pid
        && match (one.instance, other.instance) {
            (Some(one), Some(other)) => one == other,
            _ => !process_instances_are_known(),
        }
}

/// End the transport snapshotted by the CALLER, after re-verifying that the
/// same process is still the exact transport there: the instance the first look read must be the instance here,
/// and the whole command line must still be one this build ends by. Only
/// then is `terminate` called, with that snapshot — the production
/// termination pins it and sends/waits through the pin, never by number.
/// `Err`: the process is not one this command may end (or whether it is
/// cannot be told, or the number now names another instance); nothing was
/// signalled and its record is still where it was. The result of the
/// termination itself (Ended/AlreadyGone/StillThere) is the caller's.
pub(crate) fn end_transport_if_authorized(
    snapshot: &ProcessSnapshot,
    terminate: impl FnOnce(&ProcessSnapshot) -> Result<EndResult, String>,
) -> Result<EndResult, String> {
    let pid = snapshot.pid;
    match snapshot_of_role(pid, transport_termination_reading) {
        SnapshotLook::Running(now) if snapshots_are_one_process(snapshot, &now) => {
            terminate(snapshot)
        }
        SnapshotLook::Running(_) => Err(format!(
            "pid {pid} no longer names the process this command snapshotted (its instance \
             changed); nothing was ended and its record was left in place"
        )),
        SnapshotLook::Absent => Err(format!(
            "pid {pid} is not running a transport's command line; nothing was ended and its \
             record was left in place"
        )),
        SnapshotLook::Unknown(why) => Err(format!(
            "{why}; nothing was ended and its record was left in place"
        )),
    }
}

/// The production termination of a verified transport snapshot: pinned on
/// the platforms that can (pidfd / process handle), and the signal, the
/// TERM→KILL escalation and the wait all go through that one pin. Still
/// there, or unconfirmed, is `StillThere` — the caller must not remove the
/// record or start anything over it.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn end_transport_pinned(snapshot: &ProcessSnapshot) -> Result<EndResult, String> {
    let target = RestartTarget::pinned(snapshot, Role::Transport).map_err(|why| {
        format!("{why}; nothing was ended and its record was left in place")
    })?;
    match target.end("transport") {
        EndResult::StillThere => Err(format!(
            "transport (pid {}) did not end after its signals; its record was left in place \
             and nothing further was done",
            snapshot.pid
        )),
        result => Ok(result),
    }
}

/// What one `kill(2)` attempt answered.
#[cfg(unix)]
// The error inside `Failed` is only described on the platform that has no
// pin; the Linux test table constructs the variant without reading it.
#[cfg_attr(any(target_os = "linux", target_os = "macos", windows), allow(dead_code))]
#[derive(Debug)]
pub(in crate::runtime) enum SignalAttempt {
    /// The signal was accepted by the kernel.
    Sent,
    /// `ESRCH`: there is no such process — it was already gone.
    Gone,
    /// Any other failure (`EPERM` included): whether the process is still
    /// there is not known from this attempt.
    Failed(std::io::Error),
}

#[cfg(unix)]
impl SignalAttempt {
    #[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
    fn was_sent(&self) -> bool {
        matches!(self, SignalAttempt::Sent)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn describe(&self) -> String {
        match self {
            SignalAttempt::Sent => "the signal was sent".to_string(),
            SignalAttempt::Gone => "the process was already gone".to_string(),
            SignalAttempt::Failed(error) => format!("the signal failed ({error})"),
        }
    }
}

/// One `SIGKILL` attempt on Linux, where the orphan sweeps send signals.
/// The return value is what the sweep accounts: only a delivered signal is
/// counted, and even that is not a confirmed exit.
#[cfg(unix)]
pub(in crate::runtime) fn sigkill_attempt(pid: u32) -> SignalAttempt {
    // SAFETY: `kill` with the pid re-verified by the caller and a signal
    // number; no memory.
    if unsafe { libc::kill(pid as i32, libc::SIGKILL) } == 0 {
        return SignalAttempt::Sent;
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        SignalAttempt::Gone
    } else {
        SignalAttempt::Failed(error)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn signal_attempt(pid: u32, signal: libc::c_int) -> SignalAttempt {
    // SAFETY: `kill` with a real pid and a signal number; no memory.
    if unsafe { libc::kill(pid as i32, signal) } == 0 {
        return SignalAttempt::Sent;
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        SignalAttempt::Gone
    } else {
        SignalAttempt::Failed(error)
    }
}

/// What the TERM/KILL attempts and the FINAL liveness prove (issue #16,
/// r15 review, finding 4): only a dead process may be reported, and an
/// exit is "ended by this command" only when one of ITS signals was sent.
/// A signal refused with `EPERM` or a liveness query that could not be
/// answered leaves the process `StillThere` — the record must not be
/// deleted on either.
#[cfg(any(all(test, target_os = "linux"), not(any(target_os = "linux", target_os = "macos", windows))))]
pub(in crate::runtime) fn end_result_without_pin(
    term: &SignalAttempt,
    kill: Option<&SignalAttempt>,
    liveness: ProcessLiveness,
) -> EndResult {
    if liveness != ProcessLiveness::Dead {
        return EndResult::StillThere;
    }
    if term.was_sent() || kill.is_some_and(SignalAttempt::was_sent) {
        EndResult::Ended
    } else {
        EndResult::AlreadyGone
    }
}

/// Poll until `pid` is certainly dead or the limit passes. `Alive` and
/// `Unknown` are both "not dead yet": an answer that could not be had is
/// never evidence of death.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn wait_for_certain_death(pid: u32, limit: std::time::Duration) -> ProcessLiveness {
    let deadline = std::time::Instant::now() + limit;
    loop {
        let liveness = process_liveness(pid);
        if liveness == ProcessLiveness::Dead || std::time::Instant::now() >= deadline {
            return liveness;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// No pin exists on this platform: the trusted-record policy is
/// what the explicit command keeps, with the same re-check on the snapshot.
/// The record may be settled only on a reliable death: the TERM and KILL
/// results are kept, and `process_liveness` (EPERM = Alive, other probe
/// errors = Unknown) — not the boolean "may I signal it" — is what the
/// accounting reads.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn end_transport_pinned(snapshot: &ProcessSnapshot) -> Result<EndResult, String> {
    let pid = snapshot.pid;
    let instance_still_matches = || -> bool {
        if process_instances_are_known() {
            snapshot.instance.is_some()
                && omtc_lib::uds_client::process_instance(pid) == snapshot.instance
        } else {
            true
        }
    };
    if !instance_still_matches() || transport_termination_reading(pid) != RoleReading::IsRole {
        return Err(format!(
            "transport (pid {pid}) could not be verified before SIGTERM; refusing to signal a possibly reused or foreign PID"
        ));
    }
    let term = signal_attempt(pid, libc::SIGTERM);
    let mut liveness = wait_for_certain_death(pid, std::time::Duration::from_secs(5));
    let mut kill = None;
    if liveness != ProcessLiveness::Dead {
        // Re-verify BOTH process start-time instance and exact transport role
        // before escalating to SIGKILL in case the PID was recycled during grace.
        if !instance_still_matches() || transport_termination_reading(pid) != RoleReading::IsRole {
            return Err(format!(
                "transport (pid {pid}) could not be re-verified before SIGKILL; refusing to signal a possibly reused PID"
            ));
        }
        let escalation = signal_attempt(pid, libc::SIGKILL);
        liveness = wait_for_certain_death(pid, std::time::Duration::from_secs(5));
        kill = Some(escalation);
    }
    match end_result_without_pin(&term, kill.as_ref(), liveness) {
        EndResult::StillThere => Err(format!(
            "transport (pid {pid}) was not confirmed gone ({}; {}; liveness: {liveness:?}); \
             its record was left in place and nothing further was done",
            term.describe(),
            kill.as_ref()
                .map_or_else(|| "no escalation was needed".to_string(), SignalAttempt::describe)
        )),
        result => Ok(result),
    }
}

/// [`daemon_look`] for the holder.
pub(crate) async fn count_live_holder_sessions() -> Result<usize, String> {
    let sock_path = omtc_lib::holder::holder_socket_path();
    let sock = sock_path.to_string_lossy().into_owned();
    let endpoint_present = sock_path.exists()
        || omtc_lib::uds_client::HolderEndpoint::read(&sock).is_ok();
    match crate::runtime::holder_look() {
        crate::runtime::SnapshotLook::Absent if !endpoint_present => return Ok(0),
        crate::runtime::SnapshotLook::Unknown(why) if !endpoint_present => {
            return Err(format!("cannot verify pty-holder state: {why}"));
        }
        _ => {}
    }
    let endpoint = omtc_lib::uds_client::HolderEndpoint::read(&sock)
        .map_err(|e| format!("reading holder endpoint: {e}"))?;
    let trust = crate::runtime::holder_trust_at(&endpoint);
    let (live, _) =
        omtc_lib::uds_client::list_sessions_with_trust(&sock, &endpoint, false, &trust)
            .await
            .map_err(|e| format!("listing live holder sessions: {e}"))?;
    Ok(live.iter().filter(|s| s.running).count())
}

pub(crate) fn holder_look() -> SnapshotLook {
    look_at_role_record(&holder::holder_pid_path(), holder_role_reading)
}

/// What a SECOND holder look means against the one an explicit restart
/// took before it waited for the transport and the launcher's worker
///. Only `Same` may be ended as "the
/// holder this restart looked at": a holder that appeared while the
/// restart waited (`Absent` → `Running`), or one that replaced the first
/// (`Running` → another instance), is a successor and stops the restart
/// BEFORE any signal. `Absent` means the first holder went on its own;
/// `Unknown` never authorizes anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HolderAfterWait {
    /// The very process the first look snapshotted.
    Same(ProcessSnapshot),
    /// The holder the first look saw is gone.
    Absent,
    /// There was no holder at the first look; one is there now.
    Appeared(u32),
    /// The first holder's number now names another instance, or another
    /// holder replaced it.
    Replaced(u32),
    Unknown(String),
}

pub(crate) fn holder_after_wait(
    first: Option<ProcessSnapshot>,
    now: SnapshotLook,
) -> HolderAfterWait {
    match (first, now) {
        (Some(first), SnapshotLook::Running(now)) if snapshots_are_one_process(&first, &now) => {
            HolderAfterWait::Same(now)
        }
        (Some(_), SnapshotLook::Running(now)) => HolderAfterWait::Replaced(now.pid),
        (None, SnapshotLook::Running(now)) => HolderAfterWait::Appeared(now.pid),
        (_, SnapshotLook::Absent) => HolderAfterWait::Absent,
        (_, SnapshotLook::Unknown(why)) => HolderAfterWait::Unknown(why),
    }
}

/// What the FIRST look at `worker.pid` established. A `SnapshotLook` alone could not say whether the record was
/// already there before the restart: an `Absent` verdict (a dead process,
/// positively another role, or a launcher before its child exists) looked
/// exactly like "no record at all", so the transport sweep read the SAME
/// old registration as one that had "registered while the restart waited"
/// and aborted every retry. This observation keeps the registration the
/// look actually judged — its pid and process instance, even when the role
/// is `Absent` — alongside the verdict.
#[derive(Debug, Clone)]
pub(crate) struct SlotWorkerObservation {
    /// The pid the record named at the first look, if it named one.
    pub(crate) recorded_pid: Option<u32>,
    /// The instance of `recorded_pid` as that look read it; `None` when the
    /// process was gone or the platform cannot read one.
    pub(crate) recorded_instance: Option<u64>,
    /// The role verdict: Running (a worker), Absent (no record, a dead
    /// process or positively another role), or Unknown.
    pub(in crate::runtime) look: SnapshotLook,
}

impl SlotWorkerObservation {
    /// The worker snapshot, when the first look confirmed a worker.
    pub(crate) fn snapshot(&self) -> Option<ProcessSnapshot> {
        self.look.snapshot()
    }

    /// The role verdict of the first look.
    pub(crate) fn look(&self) -> &SnapshotLook {
        &self.look
    }

    /// A tolerance-only observation from one raw record read (`omtc stop`
    /// has no earlier "first look" to bind to). The role is not judged
    /// here; only whether the SAME registration is still there.
    #[cfg(unix)]
    pub(in crate::runtime) fn from_record(record: PidRecordRead) -> Self {
        let recorded_pid = match record {
            PidRecordRead::Pid(pid) => Some(pid),
            _ => None,
        };
        Self {
            recorded_pid,
            recorded_instance: recorded_pid.and_then(omtc_lib::uds_client::process_instance),
            look: SnapshotLook::Absent,
        }
    }

    /// Whether the record still names the SAME registration this
    /// observation saw: the same number on the same process instance, or a
    /// number left on a process that has certainly gone. A different
    /// number, a live number with another instance, or one whose instance
    /// cannot be read where the platform reads instances is a successor.
    pub(in crate::runtime) fn still_the_same_registration(&self, pid: u32) -> bool {
        if self.recorded_pid != Some(pid) {
            return false;
        }
        let liveness = process_liveness(pid);
        if liveness == ProcessLiveness::Dead {
            // The registration is unchanged; the process it named is no
            // owner any more.
            return true;
        }
        match (self.recorded_instance, liveness) {
            (Some(was), ProcessLiveness::Alive) => {
                omtc_lib::uds_client::process_instance(pid) == Some(was)
            }
            // No instance was read and the platform has no reader: the
            // number is the only identity this build has, as elsewhere.
            (None, ProcessLiveness::Alive) => !process_instances_are_known(),
            _ => false,
        }
    }
}

/// [`daemon_look`] for the launcher's worker (`worker.pid`), whose
/// evidence includes the image being the slot's own file and the record
/// directory ([`evidence_against`]).
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn slot_worker_look() -> SnapshotLook {
    slot_worker_look_with(|| read_pid_record(&omt_common::paths::worker_pid_path()))
}

/// [`slot_worker_look`] with the registration it judged, for the restart's
/// transport stage.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn slot_worker_observation() -> SlotWorkerObservation {
    slot_worker_observation_with(|| read_pid_record(&omt_common::paths::worker_pid_path()))
}

/// No process evidence can be had here: nothing is ever snapshotted.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn slot_worker_look() -> SnapshotLook {
    SnapshotLook::Absent
}

/// The no-evidence observation of [`slot_worker_look`]'s platform.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn slot_worker_observation() -> SlotWorkerObservation {
    SlotWorkerObservation {
        recorded_pid: None,
        recorded_instance: None,
        look: SnapshotLook::Absent,
    }
}

/// [`slot_worker_look`] over a record reader, so the timing of a Windows
/// handoff can be exercised.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn slot_worker_look_with(read: impl FnMut() -> PidRecordRead) -> SnapshotLook {
    slot_worker_observation_with(read).look
}

/// The launcher publishes its own pid before the child's. Recheck worker.pid after
/// every Absent and judge a changed pid too. Unreadable or repeatedly changing
/// registrations remain Unknown.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn slot_worker_observation_with(read: impl FnMut() -> PidRecordRead) -> SlotWorkerObservation {
    slot_worker_observation_readers(
        read,
        process_liveness,
        slot_worker_role_reading,
        omtc_lib::uds_client::process_instance,
    )
}

/// [`slot_worker_observation_with`] with the liveness, role and instance
/// readers injected, so a record that
/// vanishes between the verdict and the re-read, and two instance reads
/// that disagree, can be driven deterministically.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(in crate::runtime) fn slot_worker_observation_readers(
    mut read: impl FnMut() -> PidRecordRead,
    mut liveness_of: impl FnMut(u32) -> ProcessLiveness,
    mut role_of: impl FnMut(u32) -> RoleReading,
    mut instance_of: impl FnMut(u32) -> Option<u64>,
) -> SlotWorkerObservation {
    const JUDGMENTS: usize = 3;
    for _ in 0..JUDGMENTS {
        let pid = match read() {
            PidRecordRead::Pid(pid) => pid,
            PidRecordRead::Missing => {
                return SlotWorkerObservation {
                    recorded_pid: None,
                    recorded_instance: None,
                    look: SnapshotLook::Absent,
                }
            }
            PidRecordRead::Unparseable => {
                return SlotWorkerObservation {
                    recorded_pid: None,
                    recorded_instance: None,
                    look: SnapshotLook::Unknown(
                        "worker.pid is there but names no process".to_string(),
                    ),
                }
            }
            PidRecordRead::Unreadable(why) => {
                return SlotWorkerObservation {
                    recorded_pid: None,
                    recorded_instance: None,
                    look: SnapshotLook::Unknown(why),
                }
            }
        };
        // The INSTANCE is taken from the same observation as the verdict
        //: the role is judged between two
        // instance reads, and an `Absent` answer must keep THAT instance.
        // Reading `process_instance` again afterwards paired an old
        // process's negative verdict with whatever the number named later,
        // and read it for numbers already known dead.
        let (verdict, instance) = match liveness_of(pid) {
            ProcessLiveness::Dead => (SnapshotLook::Absent, None),
            ProcessLiveness::Unknown => (
                SnapshotLook::Unknown(format!(
                    "worker.pid names pid {pid}, and whether it is alive could not be told"
                )),
                None,
            ),
            ProcessLiveness::Alive => {
                snapshot_of_role_observed(pid, &mut role_of, &mut instance_of)
            }
        };
        if !matches!(verdict, SnapshotLook::Absent) {
            return SlotWorkerObservation {
                recorded_pid: Some(pid),
                recorded_instance: instance,
                look: verdict,
            };
        }
        // The record must still be the one this negative answer is about.
        match read() {
            PidRecordRead::Pid(now) if now != pid => {
                tracing::info!(
                    "worker.pid changed from pid {pid} to pid {now} while its role was judged; \
                     judging the new registration"
                );
                continue;
            }
            PidRecordRead::Pid(_) => {
                return SlotWorkerObservation {
                    recorded_pid: Some(pid),
                    recorded_instance: instance,
                    look: SnapshotLook::Absent,
                }
            }
            PidRecordRead::Missing => {
                // The record is GONE, not "the same registration behind a
                // negative verdict": nothing may be tolerated later (issue
                // #16, r19 review, finding 2). A number re-registered from
                // now on is a successor, so no pid and no instance are
                // carried to the transport stage.
                return SlotWorkerObservation {
                    recorded_pid: None,
                    recorded_instance: None,
                    look: SnapshotLook::Absent,
                }
            }
            PidRecordRead::Unparseable => {
                return SlotWorkerObservation {
                    recorded_pid: Some(pid),
                    recorded_instance: instance,
                    look: SnapshotLook::Unknown(
                        "worker.pid changed while its role was judged and now names no process"
                            .to_string(),
                    ),
                }
            }
            PidRecordRead::Unreadable(why) => {
                return SlotWorkerObservation {
                    recorded_pid: Some(pid),
                    recorded_instance: instance,
                    look: SnapshotLook::Unknown(format!(
                        "worker.pid changed while its role was judged and cannot be read ({why})"
                    )),
                }
            }
        }
    }
    SlotWorkerObservation {
        recorded_pid: None,
        recorded_instance: None,
        look: SnapshotLook::Unknown(
            "worker.pid kept changing while its role was judged; no single registration could be \
             judged, so no worker is read as absent"
                .to_string(),
        ),
    }
}

/// What the process a `worker.pid` registration names is: the launcher's worker, a launcher mid-handoff
/// (`Unknown`), positively another process, or unreadable (`Unknown`).
/// Extracted so the observation can inject its readers (r19 review, finding
/// 2); the handoff comments are kept where the decision is made.
#[cfg(any(target_os = "linux", windows))]
pub(in crate::runtime) fn slot_worker_role_reading(pid: u32) -> RoleReading {
    match evidence_against(pid, Role::SlotWorker) {
        Ok(()) => RoleReading::IsRole,
        Err(EvidenceError::Unknown(reason)) => RoleReading::Unknown(reason),
        Err(EvidenceError::NotThisRole(reason)) => {
            // The launcher may own worker.pid before spawning the slot image. Match
            // the worker's OMT_DIR because different profiles can share that
            // directory. A possible handoff blocks the restart.
            match handoff_evidence(pid) {
                Ok(()) => RoleReading::Unknown(format!(
                    "worker.pid names pid {pid}, a launcher of this installation \
                     that does not run the launcher slot's file yet ({reason}) — \
                     it may be a handoff in progress"
                )),
                Err(EvidenceError::Unknown(why)) => RoleReading::Unknown(format!(
                    "{reason}; whether pid {pid} is a launcher in the middle of a \
                     handoff cannot be excluded ({why})"
                )),
                Err(EvidenceError::NotThisRole(_)) => {
                    // On platforms using the launcher, respect its weaker live-worker
                    // check. Only a proven Different image releases the slot. An
                    // unreadable comparison blocks restart.
                    slot_file_process_reading(
                        pid,
                        &reason,
                        slot_image_relation(pid),
                        LAUNCHER_GATES_START,
                    )
                }
            }
        }
    }
}

/// The transport, snapshotted if its role holds right now — the test
/// [`is_daemon_running`] makes, tied to the instance ([`snapshot_of_role`]).
/// A "could not be told" is `None` here; callers that must not read it as
/// absence use [`daemon_look`] (issue #16, codex round 10, finding 5: the
/// production decision paths all read `*_look`, so this remains the tests'
/// convenience).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn daemon_snapshot() -> Option<ProcessSnapshot> {
    daemon_look().snapshot()
}

/// The holder, snapshotted if its role holds right now ([`daemon_snapshot`]).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn holder_snapshot() -> Option<ProcessSnapshot> {
    holder_look().snapshot()
}

/// The launcher's worker ([`slot_worker_look`]).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn slot_worker_snapshot() -> Option<ProcessSnapshot> {
    slot_worker_look().snapshot()
}

/// The instance a role test saw — the two reads agree, or the number is not
/// the same process throughout. Nothing
/// downstream ends a snapshot without one (`cmd_upgrade::recheck_snapshot`,
/// [`RestartTarget::pinned`]).
pub(crate) fn instance_bracketed(before: Option<u64>, after: Option<u64>) -> Option<u64> {
    match (before, after) {
        (Some(same), Some(now)) if same == now => Some(same),
        _ => None,
    }
}

/// The pid the holder's record names, read RAW — no liveness or role check.
/// [`is_holder_running`] collapses a rewritten record into `None`, which
/// would hide a changed hand from the re-read; the raw pid says whose
/// record it is.
pub(crate) fn holder_record_pid() -> Option<u32> {
    read_pid_file(&holder::holder_pid_path())
}

/// The pid the transport's record names, read raw ([`holder_record_pid`]).
pub(crate) fn transport_record_pid() -> Option<u32> {
    read_pid_file(&pid_file_path())
}

/// The pid the launcher's worker record names, read raw
/// ([`holder_record_pid`]).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn worker_record_pid() -> Option<u32> {
    read_pid_file(&omt_common::paths::worker_pid_path())
}

/// Whether [`omtc_lib::uds_client::process_instance`] can answer on this
/// platform at all.
pub(crate) fn process_instances_are_known() -> bool {
    omtc_lib::uds_client::process_instance_supported()
}
