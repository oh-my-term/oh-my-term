use super::*;

/// Whether a record naming a process in state `liveness` goes through the
/// holder judgement: every state except a
/// process that is certainly gone.
pub(in crate::runtime) fn record_needs_judgement(liveness: ProcessLiveness) -> bool {
    !matches!(liveness, ProcessLiveness::Dead)
}

/// What `ensure_holder_running` does with a pid file that names a LIVE
/// process (issue #16 W3-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum HolderAction {
    /// The holder answered — reuse it.
    Keep,
    /// The record is younger than a holder needs to publish its endpoint:
    /// judge nothing yet (neither the endpoint nor the identity), wait out
    /// the grace — see [`HOLDER_START_GRACE`].
    WaitForStartup,
    /// A live, verified holder lost its listener: recycle it.
    KillAndRespawn,
    /// Leave everything as it is — process AND pid record — and report: the
    /// holder may still own live sessions (busy / blockaded), the pid
    /// cannot be verified, or the record names another program that may
    /// still be a real holder's.
    Refuse,
}

/// Recycle only a verified local holder with ListenerGone after
/// [`HOLDER_START_GRACE`]. The pid precedes the bind, and a saturated Windows listener
/// may drop probes. Leave the record intact since a concurrent start could replace it
/// between a read and unlink. A foreign pid may still own sessions for this instance.
pub(in crate::runtime) fn decide_stale_holder(
    identity: HolderIdentity,
    probe: HolderProbe,
    starting: bool,
) -> HolderAction {
    match (probe, identity) {
        (HolderProbe::Ready, _) => HolderAction::Keep,
        (_, _) if starting => HolderAction::WaitForStartup,
        (HolderProbe::ListenerGone, HolderIdentity::Ours) => HolderAction::KillAndRespawn,
        _ => HolderAction::Refuse,
    }
}

/// A pty-holder of THIS instance, pinned for termination. The pidfd names the process itself: a signal sent through it
/// reaches the process that was verified — never whatever the number
/// points at by the time it lands.
#[cfg(target_os = "linux")]
pub(in crate::runtime) struct PinnedHolder(RestartTarget);

#[cfg(target_os = "linux")]
impl PinnedHolder {
    /// Pin `pid` as the pty-holder of this instance whose process instance
    /// was snapshotted as `instance` ([`process_start_ticks`]) BEFORE the
    /// probe: the same pin, the same three pieces of evidence and the same
    /// record check as the upgrade's restart makes —
    /// [`RestartTarget::pinned`] for [`Role::Holder`] (issue #16, codex
    /// round 9, finding 3: there used to be two pins, and only this one
    /// asked for the image, the exact role and the record directory).
    /// `None` whenever anything is missing or the kernel has no pidfd:
    /// nothing may be terminated then.
    pub(in crate::runtime) fn pin(pid: u32, instance: Option<u64>) -> Option<Self> {
        RestartTarget::pinned(&ProcessSnapshot { pid, instance }, Role::Holder)
            .ok()
            .map(Self)
    }

    /// SIGKILL the pinned holder and wait up to `limit` for it to exit.
    /// What came of it is a [`HolderExit`]: the caller may take the holder
    /// for gone on `Exited` only.
    pub(in crate::runtime) fn terminate(&self, limit: std::time::Duration) -> HolderExit {
        self.0.kill_quietly(limit)
    }
}

/// What the caller of [`PinnedHolder::terminate`] may do next: start the
/// replacement only once the old holder is CONFIRMED gone. The old code logged a warning when the signal could not be
/// sent or the exit was not seen, and started the new holder all the same.
/// Every outcome but `Exited` is a refusal: the holder keeps its record and
/// nothing is started.
/// The refusals say "retry" and nothing more: a
/// later `omtc restart` judges by the bare pid again and holds none of the
/// evidence this call had. And a signal that could not be sent says nothing
/// about the holder still running — `ESRCH` means it is gone.
#[cfg(any(test, target_os = "linux"))]
pub(in crate::runtime) fn holder_is_replaced_only_once_gone(pid: u32, outcome: HolderExit) -> Result<(), String> {
    match outcome {
        HolderExit::Exited => Ok(()),
        HolderExit::SendFailed(error) => Err(format!(
            "could not signal holder (pid {pid}) to end it: {error}. Nothing was started and the \
             record was kept — retry"
        )),
        HolderExit::WaitFailed(error) => Err(format!(
            "sent SIGKILL to holder (pid {pid}) but could not confirm it ended: {error}. Nothing \
             was started — retry"
        )),
        HolderExit::StillAlive => Err(format!(
            "holder (pid {pid}) did not end within the wait after SIGKILL. Nothing was started — \
             retry"
        )),
    }
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// The upgrade's restart targets: the pid
// snapshot of `omtc upgrade --restart-holder` survives one external query,
// and what is acted on afterwards is the snapshotted INSTANCE — never a
// bare number aged past its process. The snapshot ties the role test to
// the instance, the restart's signals go through something that names the
// process itself or not at all, and the records of the processes it ended
// are removed only while they still name them.
// ---------------------------------------------------------------------------
