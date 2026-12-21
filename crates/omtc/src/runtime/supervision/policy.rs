use super::*;

/// After ListenerGone, both preserving starts and explicit rebuilds must rule out
/// recorded and unrecorded holders before binding over an old socket. Unreadable
/// evidence blocks replacement. On Windows and macOS the process listing is
/// unavailable, so losing both record and endpoint is indistinguishable from first
/// installation.
pub(in crate::runtime) fn preserved_replacement_allowed(
    candidates: impl FnOnce() -> UnrecordedHolders,
) -> Result<(), ReplacementRefusal> {
    match preserved_holder_record_state() {
        PreservedHolderRecord::CertainlyGone => {}
        PreservedHolderRecord::Names(pid, reason) => {
            return Err(ReplacementRefusal::Certain(format!(
                "holder (pid {pid}) {reason}, and its IPC endpoint is gone. It was left \
                 running — with its sessions and its record — and nothing was started. Run \
                 `omtc restart` to rebuild it (live sessions are lost)"
            )))
        }
        PreservedHolderRecord::Unreadable(reason) => {
            return Err(ReplacementRefusal::Certain(format!(
                "the holder record {reason}, and the holder IPC endpoint is gone. Nothing \
                 was started and the record was kept — a pty-holder that lost its record may \
                 still own live sessions. If no pty-holder is running, remove {} and retry; \
                 run `omtc restart` to rebuild it (live sessions are lost)",
                holder::holder_pid_path().display()
            )))
        }
    }
    // …then every process it could still be: a holder-shaped process of this
    // instance with no record is exactly what the ordinary ensure's sweep
    // would kill, and exactly what must not be started over here.
    match candidates() {
        UnrecordedHolders::None => {}
        // No way to look on this platform: the record was all there was to
        // go by — this build's documented remainder there (a holder whose
        // record went missing is not found); see the holder notes.
        UnrecordedHolders::NotListable => {
            tracing::warn!(
                "holder IPC endpoint and record are gone, and this platform cannot list \
                 processes: a replacement is started on the record alone"
            );
        }
        // A listing that could not be made
        // is NOT a listing that found nothing. The old listing answered
        // "none" when pgrep was missing, when this instance's own scope
        // could not be read, and when a candidate's could not — and a
        // replacement was started next to a holder that might well own
        // sessions. Evidence that is missing is treated as missing.
        UnrecordedHolders::Unknown(reason) => {
            return Err(ReplacementRefusal::Certain(format!(
                "the holder IPC endpoint is gone and no record names a live process, but \
                 whether a pty-holder of this instance is still running without a record \
                 could not be told ({reason}). Nothing was swept, ended or started — a \
                 pty-holder that lost its record may still own live sessions. Run `omtc \
                 status`; retry later, or run `omtc restart` to rebuild the holder (live \
                 sessions are lost)"
            )));
        }
        UnrecordedHolders::Found(unrecorded) => {
            return Err(ReplacementRefusal::MaybeStarting(format!(
                "no pty-holder record names a live process, but {} holder-shaped process(es) \
                 of this instance without a record (pid {}) still run, and the holder IPC \
                 endpoint is gone. They were left running — with their sessions — and nothing \
                 was started. Run `omtc restart` to rebuild the holder (live sessions are \
                 lost)",
                unrecorded.len(),
                unrecorded
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    Ok(())
}

/// Why a replacement may not be started when nothing listens — and
/// whether that answer can change while a holder that is STARTING takes
/// the seat ([`start_holder_with_checked`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runtime) enum ReplacementRefusal {
    /// The evidence says no, and waiting cannot make it say otherwise
    /// (a record that names a holder, an unreadable record, a listing
    /// that could not be made).
    Certain(String),
    /// A holder-shaped process with no record: it may be a holder of a
    /// PREVIOUS build (never takes the seat), or one of THIS build between
    /// `exec` and its seat. Giving it the seat answers which.
    MaybeStarting(String),
}

/// What the pid record says about the holder, read right now — the one
/// reading behind "is a holder running", the preserving start and the
/// `omtc status` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HolderRecord {
    /// No record at all (`None`), or one whose process is certainly gone
    /// (`Some(pid)`): the previous holder has ended.
    Gone(Option<u32>),
    /// A record that IS there and cannot be read as a pid.
    Unreadable(&'static str),
    /// A record naming a live process that is verifiably this
    /// installation's holder.
    Holder(u32),
    /// A record naming a process that may be alive and is NOT verifiably
    /// the holder — `reason` says which; it may still own sessions.
    Other(u32, &'static str),
}

pub(crate) fn holder_record() -> HolderRecord {
    let path = holder::holder_pid_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // No record at all: the previous holder ended and removed it, or
        // never wrote one. Whether another is running without a record is
        // the candidate listing's question.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return HolderRecord::Gone(None);
        }
        // A record that IS there and cannot be read says nothing.
        Err(_) => return HolderRecord::Unreadable("cannot be read"),
    };
    let Some(pid) = text.trim().parse::<u32>().ok() else {
        return HolderRecord::Unreadable("names no process");
    };
    match process_liveness(pid) {
        ProcessLiveness::Dead => HolderRecord::Gone(Some(pid)),
        ProcessLiveness::Alive if holder_pid_identity(pid) == HolderIdentity::Ours => {
            HolderRecord::Holder(pid)
        }
        ProcessLiveness::Alive => HolderRecord::Other(
            pid,
            "is alive but cannot be verified to be the pty-holder",
        ),
        ProcessLiveness::Unknown => HolderRecord::Other(
            pid,
            "is named, and whether it is alive cannot be told",
        ),
    }
}

/// What the pid record says about the holder a preserving start
/// ([`ensure_holder_protected_with`]) finds no endpoint of.
pub(in crate::runtime) enum PreservedHolderRecord {
    /// No record, or one whose process is certainly gone: the previous
    /// holder has ended.
    CertainlyGone,
    /// A live process the record names — one that cannot be verified to be
    /// the holder (`reason` says which), so it may still own sessions.
    Names(u32, &'static str),
    /// The record cannot be read at all.
    Unreadable(&'static str),
}

pub(in crate::runtime) fn preserved_holder_record_state() -> PreservedHolderRecord {
    match holder_record() {
        HolderRecord::Gone(_) => PreservedHolderRecord::CertainlyGone,
        HolderRecord::Unreadable(reason) => PreservedHolderRecord::Unreadable(reason),
        HolderRecord::Holder(pid) => {
            PreservedHolderRecord::Names(pid, "is verifiably this installation's holder")
        }
        HolderRecord::Other(pid, reason) => PreservedHolderRecord::Names(pid, reason),
    }
}
